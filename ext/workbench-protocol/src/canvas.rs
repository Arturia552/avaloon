//! Shared high-performance canvas engine: SVG/HTML/Mermaid sanitization & sandboxing,
//! declarative chart validation/downsampling, UTF-16 search indexing, and content compression.

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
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
pub const CANVAS_SANDBOX_ORIGIN: &str = "https://canvas.avalonz.invalid/";
/// Virtual unroutable host allowed in `capabilities.webview.hosts`.
pub const CANVAS_SANDBOX_HOST: &str = "canvas.avalonz.invalid";
/// Mandatory Content-Security-Policy injected into every HTML and Mermaid sandbox document.
pub const CANVAS_SANDBOX_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none';";
/// Maximum rendered points per chart series before deterministic downsampling applies.
pub const CHART_DOWNSAMPLE_THRESHOLD: usize = 500;
/// Maximum UTF-8 byte length of runtime error / link click bridge payloads.
pub const CANVAS_POST_MESSAGE_MAX_BYTES: usize = 2_048;
/// Content encoding identifier for uncompressed UTF-8 canvas versions.
pub const CANVAS_CONTENT_ENCODING_PLAIN: &str = "plain";
/// Content encoding identifier for raw-deflate + base64 compressed canvas versions.
pub const CANVAS_CONTENT_ENCODING_DEFLATE_BASE64: &str = "deflate_base64";

const CANVAS_COMPRESS_THRESHOLD_BYTES: usize = 1024;
const MAX_SANITIZE_WARNINGS: usize = 32;
const MAX_UTF16_MATCHES: usize = 2_000;

/// Supported canvas content types across Phase 1 native views and Phase 2 sandbox views.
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
    /// Mermaid diagram rendered via offline WebView shell with SVG cache.
    Mermaid,
    /// Self-contained interactive HTML/CSS/JS prototype in a strict WebView sandbox.
    Html,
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
        }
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

/// Appearance theme passed to HTML and Mermaid sandbox builders and render cache keys.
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

/// Result returned by [`sanitize_svg`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SanitizedSvg {
    /// Sanitized SVG markup safe for native `resvg` / `<Image>` rendering.
    pub svg: String,
    /// Deduplicated warnings describing stripped unsafe elements or attributes.
    pub warnings: Vec<String>,
}

/// Result returned by [`wrap_html_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedHtmlSandbox {
    /// Complete HTML document with mandatory strict CSP and rate-limited bridge script.
    pub html: String,
    /// Deduplicated warnings describing stripped `<meta>` or `<base>` directives.
    pub warnings: Vec<String>,
}

/// Result returned by [`wrap_mermaid_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedMermaidSandbox {
    /// Self-contained HTML document rendering the Mermaid diagram offline.
    pub html: String,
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

/// Result returned by [`prepare_chart_spec`].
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

fn push_warning(warnings: &mut Vec<String>, message: impl Into<String>) {
    if warnings.len() >= MAX_SANITIZE_WARNINGS {
        return;
    }
    let msg = message.into();
    if !warnings.iter().any(|existing| existing == &msg) {
        warnings.push(msg);
    }
}

fn decode_html_entities(raw: &str) -> String {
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

fn parse_entity(slice: &str) -> Option<(char, usize)> {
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

fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'<' => {
                out.push_str("&lt;");
                i += 1;
            }
            b'>' => {
                out.push_str("&gt;");
                i += 1;
            }
            b'&' => {
                if let Some((_, consumed)) = parse_entity(&raw[i..]) {
                    out.push_str(&raw[i..i + consumed]);
                    i += consumed;
                } else {
                    out.push_str("&amp;");
                    i += 1;
                }
            }
            _ => {
                let ch = raw[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn normalize_scheme_probe(value: &str) -> String {
    decode_html_entities(value)
        .chars()
        .filter(|ch| !ch.is_ascii_control() && !ch.is_whitespace())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

fn is_safe_svg_fragment_href(value: &str) -> bool {
    let decoded = decode_html_entities(value);
    let trimmed = decoded.trim();
    if !trimmed.starts_with('#') || trimmed.len() <= 1 {
        return false;
    }
    !trimmed.contains(':') && !trimmed.contains("//") && !trimmed.contains('\\')
}

fn is_safe_svg_raster_data_url(value: &str) -> bool {
    let probe = normalize_scheme_probe(value);
    probe.starts_with("data:image/png;base64,")
        || probe.starts_with("data:image/jpeg;base64,")
        || probe.starts_with("data:image/jpg;base64,")
        || probe.starts_with("data:image/gif;base64,")
        || probe.starts_with("data:image/webp;base64,")
}

fn strip_css_comments(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_css_urls(css: &str, warnings: &mut Vec<String>) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 4 <= bytes.len() && css[i..i + 4].eq_ignore_ascii_case("url(") {
            let start = i + 4;
            let mut end = start;
            let mut quote: Option<u8> = None;
            while end < bytes.len() {
                let b = bytes[end];
                if let Some(q) = quote {
                    if b == b'\\' && end + 1 < bytes.len() {
                        end += 2;
                        continue;
                    }
                    if b == q {
                        quote = None;
                    }
                } else if b == b'\'' || b == b'"' {
                    quote = Some(b);
                } else if b == b')' {
                    break;
                }
                end += 1;
            }
            let inner = css[start..end].trim().trim_matches(|c| c == '"' || c == '\'');
            if is_safe_svg_fragment_href(inner) {
                let close = usize::from(end < bytes.len());
                out.push_str(&css[i..end + close]);
            } else {
                push_warning(warnings, "已移除 SVG 样式中的外部或非局部 url() 引用");
                out.push_str("none");
            }
            i = (end + usize::from(end < bytes.len())).min(bytes.len());
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn sanitize_svg_css(raw_css: &str, warnings: &mut Vec<String>) -> String {
    let no_comments = strip_css_comments(raw_css);
    let url_clean = sanitize_css_urls(&no_comments, warnings);
    let mut out = String::with_capacity(url_clean.len());
    for line in url_clean.split(';') {
        let probe = normalize_scheme_probe(line);
        if probe.contains("@import")
            || probe.contains("expression(")
            || probe.contains("javascript:")
            || probe.contains("vbscript:")
            || probe.contains("behavior:")
            || probe.contains("-moz-binding")
        {
            push_warning(warnings, "已移除 SVG 样式中的不安全规则");
            continue;
        }
        if !out.is_empty() {
            out.push(';');
        }
        out.push_str(line);
    }
    out.replace("</", "<\\/")
}

fn is_svg_blocked_subtree_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "foreignobject"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "audio"
            | "video"
            | "canvas"
            | "form"
            | "input"
            | "button"
            | "textarea"
            | "select"
            | "link"
            | "meta"
            | "base"
            | "animate"
            | "animatemotion"
            | "animatetransform"
            | "set"
            | "handler"
            | "listener"
            | "feimage"
    )
}

fn is_svg_allowed_tag(tag: &str) -> bool {
    matches!(
        tag,
        "svg"
            | "g"
            | "defs"
            | "symbol"
            | "switch"
            | "a"
            | "title"
            | "desc"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "marker"
            | "clippath"
            | "mask"
            | "pattern"
            | "lineargradient"
            | "radialgradient"
            | "stop"
            | "use"
            | "text"
            | "tspan"
            | "textpath"
            | "image"
            | "filter"
            | "fegaussianblur"
            | "feoffset"
            | "feblend"
            | "fecolormatrix"
            | "fecomponenttransfer"
            | "fefuncr"
            | "fefuncg"
            | "fefuncb"
            | "fefunca"
            | "fecomposite"
            | "fedropshadow"
            | "feflood"
            | "femerge"
            | "femergenode"
            | "femorphology"
            | "fespecularlighting"
            | "fediffuselighting"
            | "fepointlight"
            | "fedistantlight"
            | "fespotlight"
            | "feturbulence"
            | "fedisplacementmap"
            | "feconvolvematrix"
    )
}

fn is_svg_allowed_attr(attr: &str) -> bool {
    if attr.starts_with("aria-") || attr.starts_with("data-") {
        return true;
    }
    matches!(
        attr,
        "id" | "class"
            | "role"
            | "tabindex"
            | "lang"
            | "xml:space"
            | "xmlns"
            | "xmlns:xlink"
            | "viewbox"
            | "preserveaspectratio"
            | "width"
            | "height"
            | "x"
            | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "fx"
            | "fy"
            | "fr"
            | "d"
            | "points"
            | "pathlength"
            | "transform"
            | "transform-origin"
            | "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "opacity"
            | "color"
            | "display"
            | "visibility"
            | "overflow"
            | "paint-order"
            | "vector-effect"
            | "shape-rendering"
            | "text-rendering"
            | "image-rendering"
            | "color-interpolation"
            | "color-interpolation-filters"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-variant"
            | "text-anchor"
            | "text-decoration"
            | "dominant-baseline"
            | "alignment-baseline"
            | "baseline-shift"
            | "letter-spacing"
            | "word-spacing"
            | "dx"
            | "dy"
            | "rotate"
            | "textlength"
            | "lengthadjust"
            | "startoffset"
            | "method"
            | "spacing"
            | "offset"
            | "stop-color"
            | "stop-opacity"
            | "gradientunits"
            | "gradienttransform"
            | "spreadmethod"
            | "patternunits"
            | "patterncontentunits"
            | "patterntransform"
            | "clip-path"
            | "clip-rule"
            | "clippathunits"
            | "mask"
            | "maskunits"
            | "maskcontentunits"
            | "marker"
            | "marker-start"
            | "marker-mid"
            | "marker-end"
            | "markerwidth"
            | "markerheight"
            | "markerunits"
            | "refx"
            | "refy"
            | "orient"
            | "filter"
            | "filterunits"
            | "primitiveunits"
            | "stddeviation"
            | "in"
            | "in2"
            | "result"
            | "mode"
            | "type"
            | "values"
            | "operator"
            | "k1"
            | "k2"
            | "k3"
            | "k4"
            | "radius"
            | "scale"
            | "edgemode"
            | "flood-color"
            | "flood-opacity"
            | "lighting-color"
            | "style"
            | "href"
            | "xlink:href"
            | "version"
            | "focusable"
    )
}

#[derive(Debug)]
struct ParsedTag<'a> {
    name: &'a str,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(&'a str, Option<&'a str>)>,
    end: usize,
}

fn parse_markup_tag(raw: &str, start: usize) -> Option<ParsedTag<'_>> {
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

fn sanitize_svg_attr(
    tag_lower: &str,
    name: &str,
    value: Option<&str>,
    warnings: &mut Vec<String>,
) -> Option<(String, String)> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("on") && lower.len() > 2 {
        push_warning(warnings, "已移除 SVG 事件处理器属性");
        return None;
    }
    if matches!(
        lower.as_str(),
        "srcdoc" | "formaction" | "ping" | "dynsrc" | "lowsrc"
    ) {
        push_warning(warnings, format!("已移除不安全的 SVG 属性 {lower}"));
        return None;
    }
    if !is_svg_allowed_attr(&lower) {
        return None;
    }
    let val = value.unwrap_or("");
    if lower == "xmlns" {
        if val.trim() == "http://www.w3.org/2000/svg" {
            return Some((name.to_owned(), "http://www.w3.org/2000/svg".to_owned()));
        }
        push_warning(warnings, "已移除非标准 SVG xmlns 属性");
        return None;
    }
    if lower == "xmlns:xlink" {
        if val.trim() == "http://www.w3.org/1999/xlink" {
            return Some((
                name.to_owned(),
                "http://www.w3.org/1999/xlink".to_owned(),
            ));
        }
        push_warning(warnings, "已移除非标准 SVG xmlns:xlink 属性");
        return None;
    }
    if lower == "href" || lower == "xlink:href" {
        let allowed = if tag_lower == "image" {
            is_safe_svg_raster_data_url(val)
        } else if matches!(
            tag_lower,
            "use" | "textpath" | "lineargradient" | "radialgradient" | "pattern" | "filter" | "a"
        ) {
            is_safe_svg_fragment_href(val)
        } else {
            false
        };
        if allowed {
            return Some((name.to_owned(), decode_html_entities(val).trim().to_owned()));
        }
        push_warning(warnings, "已移除不安全的 SVG 外部或脚本引用");
        return None;
    }
    if lower == "style" {
        let cleaned = sanitize_svg_css(&decode_html_entities(val), warnings);
        let trimmed = cleaned.trim();
        return (!trimmed.is_empty()).then(|| (name.to_owned(), trimmed.to_owned()));
    }
    let probe = normalize_scheme_probe(val);
    if probe.contains("javascript:")
        || probe.contains("vbscript:")
        || probe.contains("expression(")
    {
        push_warning(warnings, "已移除 SVG 属性中的脚本表达式");
        return None;
    }
    if probe.contains("url(") {
        let cleaned = sanitize_css_urls(&decode_html_entities(val), warnings);
        return Some((name.to_owned(), cleaned));
    }
    Some((name.to_owned(), decode_html_entities(val)))
}

fn skip_doctype_or_decl(raw: &str, start: usize) -> usize {
    let bytes = raw.as_bytes();
    let mut i = start + 2;
    let mut bracket_depth = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'[' {
            bracket_depth += 1;
        } else if b == b']' && bracket_depth > 0 {
            bracket_depth -= 1;
        } else if b == b'>' && bracket_depth == 0 {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn emit_sanitized_svg_open_tag(
    out: &mut String,
    tag: &ParsedTag<'_>,
    lower: &str,
    warnings: &mut Vec<String>,
) {
    out.push('<');
    out.push_str(tag.name);
    let mut has_xmlns = false;
    for (attr_name, attr_val) in &tag.attrs {
        if let Some((k, v)) = sanitize_svg_attr(lower, attr_name, *attr_val, warnings) {
            if k.eq_ignore_ascii_case("xmlns") {
                has_xmlns = true;
            }
            out.push(' ');
            out.push_str(&k);
            out.push_str("=\"");
            out.push_str(&escape_xml_attr(&v));
            out.push('"');
        }
    }
    if lower == "svg" && !has_xmlns {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
    }
    if tag.self_closing {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

fn handle_svg_tag(
    tag: &ParsedTag<'_>,
    out: &mut String,
    warnings: &mut Vec<String>,
    skip_stack: &mut Vec<String>,
    in_style: &mut bool,
    style_buf: &mut String,
) {
    let lower = tag.name.to_ascii_lowercase();
    if *in_style {
        if tag.closing && lower == "style" {
            let cleaned = sanitize_svg_css(style_buf, warnings);
            style_buf.clear();
            *in_style = false;
            if !cleaned.trim().is_empty() {
                out.push_str("<style>");
                out.push_str(&cleaned);
                out.push_str("</style>");
            }
        }
        return;
    }
    if !skip_stack.is_empty() {
        if tag.closing {
            if let Some(pos) = skip_stack.iter().rposition(|name| name == &lower) {
                skip_stack.truncate(pos);
            }
        } else if !tag.self_closing && skip_stack.last().is_some_and(|name| name == &lower) {
            skip_stack.push(lower);
        }
        return;
    }
    if is_svg_blocked_subtree_tag(&lower) {
        push_warning(warnings, format!("已移除不安全的 SVG 标签 <{lower}>"));
        if !tag.closing && !tag.self_closing {
            skip_stack.push(lower);
        }
        return;
    }
    if lower == "style" {
        if !tag.closing && !tag.self_closing {
            *in_style = true;
            style_buf.clear();
        }
        return;
    }
    if !is_svg_allowed_tag(&lower) {
        push_warning(warnings, format!("已过滤不支持的 SVG 标签 <{lower}>"));
        return;
    }
    if tag.closing {
        out.push_str("</");
        out.push_str(tag.name);
        out.push('>');
        return;
    }
    emit_sanitized_svg_open_tag(out, tag, &lower, warnings);
}

/// Sanitizes SVG markup using a single-pass, non-backtracking whitelist scanner.
///
/// Strips unsafe elements (`<script>`, `<foreignObject>`, embedded objects/media/forms),
/// `on*` event attributes, DTD/entity declarations, external `href`/`xlink:href` URLs,
/// and non-local CSS `url(...)` rules while preserving safe vector geometry and styling.
#[must_use]
pub fn sanitize_svg(raw: &str) -> SanitizedSvg {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut warnings = Vec::new();
    let mut skip_stack: Vec<String> = Vec::new();
    let mut in_style = false;
    let mut style_buf = String::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = raw[i..].find('<').map_or(bytes.len(), |off| i + off);
            let text = &raw[i..next];
            if in_style {
                style_buf.push_str(text);
            } else if skip_stack.is_empty() {
                out.push_str(&escape_xml_text(text));
            }
            i = next;
            continue;
        }
        if raw[i..].starts_with("<!--") {
            i = raw[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |off| i + 4 + off + 3);
            continue;
        }
        if raw[i..].starts_with("<![CDATA[") {
            let end = raw[i + 9..]
                .find("]]>")
                .map_or(bytes.len(), |off| i + 9 + off);
            let cdata = &raw[i + 9..end];
            if in_style {
                style_buf.push_str(cdata);
            } else if skip_stack.is_empty() {
                out.push_str(&escape_xml_text(cdata));
            }
            i = (end + 3).min(bytes.len());
            continue;
        }
        if raw[i..].starts_with("<?") {
            i = raw[i + 2..]
                .find("?>")
                .map_or(bytes.len(), |off| i + 2 + off + 2);
            continue;
        }
        if raw[i..].starts_with("<!") {
            push_warning(&mut warnings, "已移除 SVG DOCTYPE/实体声明");
            i = skip_doctype_or_decl(raw, i);
            continue;
        }
        let Some(tag) = parse_markup_tag(raw, i) else {
            if skip_stack.is_empty() && !in_style {
                out.push_str("&lt;");
            }
            i += 1;
            continue;
        };
        i = tag.end;
        handle_svg_tag(
            &tag,
            &mut out,
            &mut warnings,
            &mut skip_stack,
            &mut in_style,
            &mut style_buf,
        );
    }

    SanitizedSvg {
        svg: out.trim().to_owned(),
        warnings,
    }
}

fn find_raw_text_end(raw: &str, start: usize, close_tag: &str) -> usize {
    let bytes = raw.as_bytes();
    let needle_len = close_tag.len();
    let mut i = start;
    while i + needle_len <= bytes.len() {
        if bytes[i] == b'<'
            && bytes.get(i + 1) == Some(&b'/')
            && raw[i..i + needle_len].eq_ignore_ascii_case(close_tag)
        {
            let after = bytes.get(i + needle_len).copied();
            if after.is_none_or(|b| b == b'>' || b.is_ascii_whitespace()) {
                return raw[i..]
                    .find('>')
                    .map_or(bytes.len(), |off| i + off + 1);
            }
        }
        i += 1;
    }
    bytes.len()
}

fn html_sandbox_preamble(theme: CanvasTheme) -> String {
    let (scheme, bg, fg, muted, border) = match theme {
        CanvasTheme::Light => ("light", "#f6f5f1", "#1e201f", "#5a605d", "#e3e2db"),
        CanvasTheme::Dark => ("dark", "#141514", "#ecebe6", "#9a9e9a", "#2c302e"),
    };
    format!(
        "<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_SANDBOX_CSP}\">\
<style>:where(html,body){{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;box-sizing:border-box;}}:where(*,*::before,*::after){{box-sizing:inherit;}}:where(hr){{border:0;border-top:1px solid {border};}}:where(small){{color:{muted};}}</style>\
<script>(function(){{\
var sent=0,lastErr=0,lastH=-1,resizeTimer=0;\
function post(o){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}}catch(_){{}}}}\
function trunc(s){{s=String(s==null?'':s);return s.length>1800?s.slice(0,1800):s;}}\
function emitErr(msg,line,col){{var now=Date.now();if(sent>=20)return;if(sent>=5&&now-lastErr<100)return;sent++;lastErr=now;var p={{type:'runtime_error',message:trunc(msg)}};if(typeof line==='number'&&isFinite(line)&&line>0)p.line=Math.trunc(line);if(typeof col==='number'&&isFinite(col)&&col>0)p.col=Math.trunc(col);post(p);}}\
window.addEventListener('error',function(e){{emitErr(e&&(e.message||(e.error&&e.error.message))||'Script error',e&&e.lineno,e&&e.colno);}});\
window.addEventListener('unhandledrejection',function(e){{var r=e&&e.reason;emitErr(r&&r.message?r.message:String(r||'Unhandled promise rejection'));}});\
var origErr=console&&console.error?console.error.bind(console):null;\
if(console){{console.error=function(){{try{{var parts=[];for(var i=0;i<arguments.length;i++)parts.push(typeof arguments[i]==='string'?arguments[i]:String(arguments[i]));emitErr(parts.join(' '));}}catch(_){{}}if(origErr)origErr.apply(console,arguments);}};}}\
document.addEventListener('click',function(e){{var el=e.target;while(el&&el.tagName!=='A')el=el.parentElement;if(!el)return;var href=el.getAttribute('href');if(!href||href.charAt(0)==='#')return;e.preventDefault();post({{type:'link_click',href:trunc(href)}});}},true);\
function reportHeight(){{var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);if(h>0&&h!==lastH){{lastH=h;post({{type:'resize',height:h}});}}}}\
function onReady(){{post({{type:'ready'}});reportHeight();if(typeof ResizeObserver==='function'&&document.body){{try{{new ResizeObserver(function(){{if(resizeTimer)clearTimeout(resizeTimer);resizeTimer=setTimeout(reportHeight,80);}}).observe(document.body);}}catch(_){{}}}}}}\
if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',onReady);else onReady();\
window.addEventListener('load',reportHeight);\
}})();</script>"
    )
}

fn is_blocked_meta_http_equiv(tag: &ParsedTag<'_>) -> bool {
    tag.attrs.iter().any(|(k, v)| {
        if !k.eq_ignore_ascii_case("http-equiv") {
            return false;
        }
        let equiv = decode_html_entities(v.unwrap_or(""))
            .trim()
            .to_ascii_lowercase();
        matches!(
            equiv.as_str(),
            "refresh"
                | "content-security-policy"
                | "content-security-policy-report-only"
                | "set-cookie"
        )
    })
}

fn assemble_wrapped_html(
    cleaned: &str,
    theme: CanvasTheme,
    head_insert_at: Option<usize>,
    html_insert_at: Option<usize>,
) -> String {
    let preamble = html_sandbox_preamble(theme);
    if let Some(pos) = head_insert_at {
        let mut out = String::with_capacity(cleaned.len() + preamble.len());
        out.push_str(&cleaned[..pos]);
        out.push_str(&preamble);
        out.push_str(&cleaned[pos..]);
        out
    } else if let Some(pos) = html_insert_at {
        let mut out = String::with_capacity(cleaned.len() + preamble.len() + 13);
        out.push_str(&cleaned[..pos]);
        out.push_str("<head>");
        out.push_str(&preamble);
        out.push_str("</head>");
        out.push_str(&cleaned[pos..]);
        out
    } else {
        let theme_attr = theme.as_str();
        format!(
            "<!doctype html><html lang=\"zh-CN\" data-avalonz-theme=\"{theme_attr}\"><head>{preamble}</head><body>{cleaned}</body></html>"
        )
    }
}

/// Strips dangerous `<meta>`/`<base>` directives from `raw` HTML and wraps it with the mandatory
/// strict CSP (`connect-src 'none'`) and rate-limited `window.nsh.postMessage` monitor bridge.
#[must_use]
pub fn wrap_html_sandbox(raw: &str, theme: CanvasTheme) -> WrappedHtmlSandbox {
    let bytes = raw.as_bytes();
    let mut cleaned = String::with_capacity(raw.len());
    let mut warnings = Vec::new();
    let mut head_insert_at: Option<usize> = None;
    let mut html_insert_at: Option<usize> = None;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = raw[i..].find('<').map_or(bytes.len(), |off| i + off);
            cleaned.push_str(&raw[i..next]);
            i = next;
            continue;
        }
        if raw[i..].starts_with("<!--") {
            let end = raw[i + 4..]
                .find("-->")
                .map_or(bytes.len(), |off| i + 4 + off + 3);
            cleaned.push_str(&raw[i..end]);
            i = end;
            continue;
        }
        if raw[i..].starts_with("<!") || raw[i..].starts_with("<?") {
            let end = raw[i..].find('>').map_or(bytes.len(), |off| i + off + 1);
            cleaned.push_str(&raw[i..end]);
            i = end;
            continue;
        }
        let Some(tag) = parse_markup_tag(raw, i) else {
            cleaned.push('<');
            i += 1;
            continue;
        };
        let lower = tag.name.to_ascii_lowercase();
        let raw_slice = &raw[i..tag.end];
        i = tag.end;

        if !tag.closing && lower == "base" {
            push_warning(&mut warnings, "已移除 HTML 中的 <base> 标签");
            continue;
        }
        if !tag.closing && lower == "meta" && is_blocked_meta_http_equiv(&tag) {
            push_warning(
                &mut warnings,
                "已移除 HTML 中受限的 <meta http-equiv> 指令",
            );
            continue;
        }

        cleaned.push_str(raw_slice);
        if !tag.closing && !tag.self_closing {
            if lower == "head" && head_insert_at.is_none() {
                head_insert_at = Some(cleaned.len());
            } else if lower == "html" && html_insert_at.is_none() {
                html_insert_at = Some(cleaned.len());
            } else if lower == "script" {
                let end = find_raw_text_end(raw, i, "</script");
                cleaned.push_str(&raw[i..end]);
                i = end;
            } else if lower == "style" {
                let end = find_raw_text_end(raw, i, "</style");
                cleaned.push_str(&raw[i..end]);
                i = end;
            }
        }
    }

    WrappedHtmlSandbox {
        html: assemble_wrapped_html(&cleaned, theme, head_insert_at, html_insert_at),
        warnings,
    }
}

fn json_for_script_tag(value: &Value) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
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

fn escape_inline_script_closing_tags(script: &str) -> String {
    let bytes = script.as_bytes();
    let mut out = String::with_capacity(script.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 8 <= bytes.len() && script[i..i + 8].eq_ignore_ascii_case("</script") {
            out.push_str("<\\/");
            out.push_str(&script[i + 2..i + 8]);
            i += 8;
            continue;
        }
        let ch = script[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Wraps Mermaid diagram source into an offline strict-CSP HTML shell that renders with
/// `mermaid_script` and emits `mermaid_svg`, `ready`, `resize`, or `runtime_error` messages.
#[must_use]
pub fn wrap_mermaid_sandbox(
    source: &str,
    theme: CanvasTheme,
    mermaid_script: &str,
) -> WrappedMermaidSandbox {
    let (scheme, bg, fg, err_bg, err_fg, mermaid_theme, theme_vars) = match theme {
        CanvasTheme::Light => (
            "light",
            "#ffffff",
            "#1e201f",
            "#fdf2f1",
            "#a83b32",
            "base",
            json!({
                "primaryColor": "#e3efef",
                "primaryTextColor": "#1e201f",
                "primaryBorderColor": "#2f6b70",
                "lineColor": "#5a605d",
                "secondaryColor": "#f0efe9",
                "tertiaryColor": "#f6f5f1",
                "background": "#ffffff",
                "mainBkg": "#ffffff",
                "fontFamily": "system-ui, -apple-system, Segoe UI, Roboto, sans-serif"
            }),
        ),
        CanvasTheme::Dark => (
            "dark",
            "#1f2221",
            "#ecebe6",
            "#2d1c1b",
            "#e28479",
            "dark",
            json!({
                "primaryColor": "#1d3133",
                "primaryTextColor": "#ecebe6",
                "primaryBorderColor": "#72b7bb",
                "lineColor": "#9a9e9a",
                "secondaryColor": "#262a28",
                "tertiaryColor": "#191b1a",
                "background": "#1f2221",
                "mainBkg": "#1f2221",
                "fontFamily": "system-ui, -apple-system, Segoe UI, Roboto, sans-serif"
            }),
        ),
    };

    let source_json = json_for_script_tag(&Value::String(source.to_owned()));
    let config_json = json_for_script_tag(&json!({
        "startOnLoad": false,
        "securityLevel": "strict",
        "theme": mermaid_theme,
        "themeVariables": theme_vars
    }));
    let safe_script = escape_inline_script_closing_tags(mermaid_script);

    let html = format!(
        "<!doctype html><html lang=\"zh-CN\"><head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\">\
<meta http-equiv=\"Content-Security-Policy\" content=\"{CANVAS_SANDBOX_CSP}\">\
<style>\
html,body{{color-scheme:{scheme};background:{bg};color:{fg};margin:0;padding:16px;font-family:system-ui,-apple-system,Segoe UI,Roboto,sans-serif;}}\
#diagram{{display:flex;justify-content:center;align-items:flex-start;min-height:48px;overflow:auto;}}\
#diagram svg{{max-width:100%;height:auto;}}\
#error{{display:none;padding:12px;border-radius:8px;background:{err_bg};color:{err_fg};font-size:13px;white-space:pre-wrap;word-break:break-word;}}\
</style>\
</head><body>\
<div id=\"diagram\"></div><pre id=\"error\"></pre>\
<script>{safe_script}</script>\
<script>(function(){{\
var source={source_json};\
var config={config_json};\
function post(o){{try{{if(window.nsh&&typeof window.nsh.postMessage==='function')window.nsh.postMessage(JSON.stringify(o));}}catch(_){{}}}}\
function fail(msg){{var text=String(msg||'Mermaid 渲染失败');if(text.length>1800)text=text.slice(0,1800);var el=document.getElementById('error');if(el){{el.textContent=text;el.style.display='block';}}post({{type:'runtime_error',message:text}});}}\
async function run(){{\
var lib=window.mermaid;\
if(!lib||typeof lib.render!=='function'){{fail('离线 Mermaid 运行时未加载');return;}}\
try{{\
lib.initialize(config);\
var result=await lib.render('avalonz-mermaid-diagram',source);\
var svg=typeof result==='string'?result:(result&&typeof result.svg==='string'?result.svg:'');\
if(!svg){{fail('Mermaid 未生成有效 SVG');return;}}\
var host=document.getElementById('diagram');\
if(host)host.innerHTML=svg;\
post({{type:'mermaid_svg',svg:svg}});\
post({{type:'ready'}});\
var h=Math.max(document.documentElement?document.documentElement.scrollHeight:0,document.body?document.body.scrollHeight:0);\
if(h>0)post({{type:'resize',height:h}});\
}}catch(err){{fail(err&&err.message?err.message:String(err));}}\
}}\
run();\
}})();</script>\
</body></html>"
    );

    WrappedMermaidSandbox { html }
}

fn opt_nonempty_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn value_as_finite_f64(value: Option<&Value>) -> Option<f64> {
    let raw = value?;
    match raw {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn value_as_label(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn downsample_lttb<T: Clone>(points: &[(f64, f64, T)], threshold: usize) -> Vec<T> {
    if points.len() <= threshold || threshold < 3 {
        return points.iter().map(|(_, _, item)| item.clone()).collect();
    }
    let mut sampled = Vec::with_capacity(threshold);
    sampled.push(points[0].2.clone());
    let bucket_size = (points.len() - 2) as f64 / (threshold - 2) as f64;
    let mut a_idx = 0usize;

    for i in 0..(threshold - 2) {
        let avg_start = (((i + 1) as f64) * bucket_size).floor() as usize + 1;
        let avg_end = ((((i + 2) as f64) * bucket_size).floor() as usize + 1).min(points.len());
        let avg_slice = &points[avg_start..avg_end];
        let (avg_x, avg_y) = if avg_slice.is_empty() {
            (points[points.len() - 1].0, points[points.len() - 1].1)
        } else {
            let len = avg_slice.len() as f64;
            let sx: f64 = avg_slice.iter().map(|(x, _, _)| *x).sum();
            let sy: f64 = avg_slice.iter().map(|(_, y, _)| *y).sum();
            (sx / len, sy / len)
        };

        let range_start = ((i as f64) * bucket_size).floor() as usize + 1;
        let range_end = ((((i + 1) as f64) * bucket_size).floor() as usize + 1).min(points.len() - 1);
        let (ax, ay, _) = &points[a_idx];
        let mut best_area = -1.0f64;
        let mut best_idx = range_start.min(points.len() - 1);
        for (idx, (px, py, _)) in points.iter().enumerate().take(range_end).skip(range_start) {
            let area = ((ax - avg_x) * (py - ay) - (ax - px) * (avg_y - ay)).abs() * 0.5;
            if area > best_area {
                best_area = area;
                best_idx = idx;
            }
        }
        sampled.push(points[best_idx].2.clone());
        a_idx = best_idx;
    }
    sampled.push(points[points.len() - 1].2.clone());
    sampled
}

fn downsample_stride<T: Clone>(items: &[T], threshold: usize) -> Vec<T> {
    if items.len() <= threshold || threshold < 2 {
        return items.to_vec();
    }
    let mut out = Vec::with_capacity(threshold);
    let last = items.len() - 1;
    let step = last as f64 / (threshold - 1) as f64;
    for i in 0..threshold {
        let idx = if i + 1 == threshold {
            last
        } else {
            ((i as f64) * step).round() as usize
        };
        out.push(items[idx.min(last)].clone());
    }
    out
}

fn pad_numeric_domain(mut min_v: f64, mut max_v: f64, anchor_zero: bool) -> [f64; 2] {
    if anchor_zero {
        if min_v > 0.0 {
            min_v = 0.0;
        }
        if max_v < 0.0 {
            max_v = 0.0;
        }
    }
    if (max_v - min_v).abs() < f64::EPSILON {
        let pad = if min_v == 0.0 {
            1.0
        } else {
            min_v.abs() * 0.1
        };
        [min_v - pad, max_v + pad]
    } else {
        [min_v, max_v]
    }
}

fn detect_sankey_cycle(node_count: usize, links: &[NormalizedSankeyLink]) -> bool {
    let mut indegree = vec![0usize; node_count];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for link in links {
        if link.source == link.target {
            return true;
        }
        adj[link.source].push(link.target);
        indegree[link.target] += 1;
    }
    let mut queue = VecDeque::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(idx);
        }
    }
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        for &next in &adj[node] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                queue.push_back(next);
            }
        }
    }
    visited != node_count
}

struct CartesianRow {
    orig_idx: usize,
    x_num: Option<f64>,
    y_val: f64,
    series: String,
    row: Value,
}

fn downsample_cartesian_groups(
    rows: Vec<CartesianRow>,
    has_series: bool,
    use_linear_x: bool,
    spec: &mut NormalizedChartSpec,
) -> Vec<(usize, Value)> {
    let mut grouped: Vec<(String, Vec<CartesianRow>)> = Vec::new();
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    for item in rows {
        let slot = if let Some(&existing) = group_idx.get(&item.series) {
            existing
        } else {
            let next = grouped.len();
            group_idx.insert(item.series.clone(), next);
            grouped.push((item.series.clone(), Vec::new()));
            next
        };
        grouped[slot].1.push(item);
    }

    let mut final_rows: Vec<(usize, Value)> = Vec::new();
    for (series_name, pts) in grouped {
        if has_series && !series_name.is_empty() {
            spec.series_names.push(series_name);
        }
        if pts.len() > CHART_DOWNSAMPLE_THRESHOLD {
            spec.downsampled = true;
            if use_linear_x {
                let lttb_input: Vec<(f64, f64, (usize, Value))> = pts
                    .into_iter()
                    .enumerate()
                    .map(|(ord, item)| {
                        (
                            item.x_num.unwrap_or(ord as f64),
                            item.y_val,
                            (item.orig_idx, item.row),
                        )
                    })
                    .collect();
                final_rows.extend(downsample_lttb(&lttb_input, CHART_DOWNSAMPLE_THRESHOLD));
            } else {
                let stride_input: Vec<(usize, Value)> = pts
                    .into_iter()
                    .map(|item| (item.orig_idx, item.row))
                    .collect();
                final_rows.extend(downsample_stride(&stride_input, CHART_DOWNSAMPLE_THRESHOLD));
            }
        } else {
            final_rows.extend(pts.into_iter().map(|item| (item.orig_idx, item.row)));
        }
    }
    final_rows.sort_by_key(|(orig_idx, _)| *orig_idx);
    final_rows
}

fn prepare_cartesian_chart(
    chart_type: ChartType,
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let x_field = opt_nonempty_str(obj, "xField").unwrap_or_else(|| "x".to_owned());
    let y_field = opt_nonempty_str(obj, "yField")
        .or_else(|| opt_nonempty_str(obj, "valueField"))
        .unwrap_or_else(|| "y".to_owned());
    let series_field = opt_nonempty_str(obj, "seriesField");

    let mut cleaned: Vec<CartesianRow> = Vec::with_capacity(raw_data.len());
    let mut all_x_numeric = true;

    for item in raw_data {
        let Some(row) = item.as_object() else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(y_val) = value_as_finite_f64(row.get(&y_field)) else {
            spec.dropped_rows += 1;
            continue;
        };
        let x_num = value_as_finite_f64(row.get(&x_field));
        if value_as_label(row.get(&x_field)).is_none() {
            spec.dropped_rows += 1;
            continue;
        }
        if x_num.is_none() {
            all_x_numeric = false;
        }
        let series = series_field
            .as_deref()
            .and_then(|sf| value_as_label(row.get(sf)))
            .unwrap_or_default();
        let mut clean_row = row.clone();
        clean_row.insert(y_field.clone(), Value::from(y_val));
        if let Some(xn) = x_num
            && chart_type != ChartType::Bar
        {
            clean_row.insert(x_field.clone(), Value::from(xn));
        }
        cleaned.push(CartesianRow {
            orig_idx: cleaned.len(),
            x_num,
            y_val,
            series,
            row: Value::Object(clean_row),
        });
    }

    if cleaned.is_empty() {
        return Err(format!(
            "图表缺少有效数据行（需包含字段 {x_field} 与数值字段 {y_field}）"
        ));
    }

    let use_linear_x = all_x_numeric && chart_type != ChartType::Bar;
    spec.original_point_count = cleaned.len();
    let final_rows =
        downsample_cartesian_groups(cleaned, series_field.is_some(), use_linear_x, &mut spec);

    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut seen_cats = HashSet::new();
    for (_, row) in &final_rows {
        if let Some(y_val) = value_as_finite_f64(row.get(&y_field)) {
            min_y = min_y.min(y_val);
            max_y = max_y.max(y_val);
        }
        if use_linear_x {
            if let Some(x_val) = value_as_finite_f64(row.get(&x_field)) {
                min_x = min_x.min(x_val);
                max_x = max_x.max(x_val);
            }
        } else if let Some(cat) = value_as_label(row.get(&x_field))
            && seen_cats.insert(cat.clone())
        {
            spec.x_categories.push(cat);
        }
    }

    spec.x_field = Some(x_field);
    spec.y_field = Some(y_field);
    spec.series_field = series_field;
    spec.x_scale_type = if use_linear_x {
        spec.x_domain = Some(pad_numeric_domain(min_x, max_x, false));
        "linear".to_owned()
    } else if chart_type == ChartType::Bar {
        "band".to_owned()
    } else {
        "point".to_owned()
    };
    spec.y_domain = Some(pad_numeric_domain(
        min_y,
        max_y,
        matches!(chart_type, ChartType::Bar | ChartType::Area),
    ));
    spec.data = final_rows.into_iter().map(|(_, row)| row).collect();
    spec.rendered_point_count = spec.data.len();

    if spec.downsampled {
        spec.warnings.push(format!(
            "单序列超过 {CHART_DOWNSAMPLE_THRESHOLD} 点，已自动降采样为 {} 点展示",
            spec.rendered_point_count
        ));
    }
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效或非有限数值记录", spec.dropped_rows));
    }
    Ok(spec)
}

fn prepare_pie_chart(
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let label_field = opt_nonempty_str(obj, "labelField")
        .or_else(|| opt_nonempty_str(obj, "xField"))
        .or_else(|| opt_nonempty_str(obj, "seriesField"))
        .unwrap_or_else(|| "label".to_owned());
    let value_field = opt_nonempty_str(obj, "valueField")
        .or_else(|| opt_nonempty_str(obj, "yField"))
        .unwrap_or_else(|| "value".to_owned());

    let mut rows = Vec::with_capacity(raw_data.len());
    for item in raw_data {
        let Some(row) = item.as_object() else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(label) = value_as_label(row.get(&label_field)) else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(val) = value_as_finite_f64(row.get(&value_field)).filter(|&v| v > 0.0) else {
            spec.dropped_rows += 1;
            continue;
        };
        let mut clean_row = row.clone();
        clean_row.insert(label_field.clone(), Value::String(label.clone()));
        clean_row.insert(value_field.clone(), Value::from(val));
        spec.series_names.push(label);
        rows.push(Value::Object(clean_row));
    }

    if rows.is_empty() {
        return Err(format!(
            "饼图缺少有效正数数据行（需包含 {label_field} 与正数值字段 {value_field}）"
        ));
    }
    spec.label_field = Some(label_field);
    spec.value_field = Some(value_field);
    spec.x_scale_type = "none".to_owned();
    spec.original_point_count = rows.len();
    spec.rendered_point_count = rows.len();
    spec.data = rows;
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效或非正数值扇区", spec.dropped_rows));
    }
    Ok(spec)
}

fn parse_explicit_sankey(
    raw_data: &[Value],
    raw_links: &[Value],
    fields: (&str, &str, &str, &str),
    dropped_rows: &mut usize,
) -> (Vec<Value>, Vec<NormalizedSankeyLink>) {
    let (label_field, source_field, target_field, value_field) = fields;
    let mut nodes: Vec<Value> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    for item in raw_data {
        let Some(row) = item.as_object() else {
            *dropped_rows += 1;
            continue;
        };
        let Some(name) =
            value_as_label(row.get(label_field)).or_else(|| value_as_label(row.get("id")))
        else {
            *dropped_rows += 1;
            continue;
        };
        let idx = nodes.len();
        node_index.entry(name.clone()).or_insert(idx);
        if let Some(id_val) = value_as_label(row.get("id")) {
            node_index.entry(id_val).or_insert(idx);
        }
        let mut clean_row = row.clone();
        clean_row.insert(label_field.to_owned(), Value::String(name));
        nodes.push(Value::Object(clean_row));
    }

    let mut links = Vec::new();
    for item in raw_links {
        let Some(row) = item.as_object() else {
            *dropped_rows += 1;
            continue;
        };
        let resolve = |raw: Option<&Value>| -> Option<usize> {
            match raw? {
                Value::Number(n) => n
                    .as_u64()
                    .and_then(|u| usize::try_from(u).ok())
                    .filter(|&i| i < nodes.len()),
                Value::String(s) => node_index.get(s.trim()).copied(),
                _ => None,
            }
        };
        let (Some(src), Some(dst), Some(val)) = (
            resolve(row.get(source_field)),
            resolve(row.get(target_field)),
            value_as_finite_f64(row.get(value_field)).filter(|&v| v > 0.0),
        ) else {
            *dropped_rows += 1;
            continue;
        };
        links.push(NormalizedSankeyLink {
            source: src,
            target: dst,
            value: val,
        });
    }
    (nodes, links)
}

fn parse_flat_sankey(
    raw_data: &[Value],
    fields: (&str, &str, &str, &str),
    dropped_rows: &mut usize,
) -> (Vec<Value>, Vec<NormalizedSankeyLink>) {
    let (label_field, source_field, target_field, value_field) = fields;
    let mut nodes: Vec<Value> = Vec::new();
    let mut node_index: HashMap<String, usize> = HashMap::new();
    let mut links = Vec::new();
    for item in raw_data {
        let Some(row) = item.as_object() else {
            *dropped_rows += 1;
            continue;
        };
        let (Some(src_name), Some(dst_name), Some(val)) = (
            value_as_label(row.get(source_field)),
            value_as_label(row.get(target_field)),
            value_as_finite_f64(row.get(value_field)).filter(|&v| v > 0.0),
        ) else {
            *dropped_rows += 1;
            continue;
        };
        let src = *node_index.entry(src_name.clone()).or_insert_with(|| {
            let idx = nodes.len();
            nodes.push(json!({ label_field: src_name }));
            idx
        });
        let dst = *node_index.entry(dst_name.clone()).or_insert_with(|| {
            let idx = nodes.len();
            nodes.push(json!({ label_field: dst_name }));
            idx
        });
        links.push(NormalizedSankeyLink {
            source: src,
            target: dst,
            value: val,
        });
    }
    (nodes, links)
}

fn prepare_sankey_chart(
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let label_field = opt_nonempty_str(obj, "labelField")
        .or_else(|| opt_nonempty_str(obj, "idField"))
        .unwrap_or_else(|| "name".to_owned());
    let source_field = opt_nonempty_str(obj, "sourceField").unwrap_or_else(|| "source".to_owned());
    let target_field = opt_nonempty_str(obj, "targetField").unwrap_or_else(|| "target".to_owned());
    let value_field = opt_nonempty_str(obj, "valueField").unwrap_or_else(|| "value".to_owned());
    let fields = (
        label_field.as_str(),
        source_field.as_str(),
        target_field.as_str(),
        value_field.as_str(),
    );

    let (nodes, links) = if let Some(raw_links) = obj.get("links").and_then(Value::as_array) {
        parse_explicit_sankey(raw_data, raw_links, fields, &mut spec.dropped_rows)
    } else {
        parse_flat_sankey(raw_data, fields, &mut spec.dropped_rows)
    };

    if nodes.is_empty() || links.is_empty() {
        return Err("桑基图缺少有效节点或正流量连线".to_owned());
    }
    if detect_sankey_cycle(nodes.len(), &links) {
        return Err("桑基图连线存在环路，无法布局".to_owned());
    }

    spec.label_field = Some(label_field);
    spec.value_field = Some(value_field);
    spec.x_scale_type = "none".to_owned();
    spec.original_point_count = links.len();
    spec.rendered_point_count = links.len();
    spec.data = nodes;
    spec.links = links;
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效节点或连线记录", spec.dropped_rows));
    }
    Ok(spec)
}

fn prepare_treemap_chart(
    obj: &Map<String, Value>,
    raw_data: &[Value],
    mut spec: NormalizedChartSpec,
) -> Result<NormalizedChartSpec, String> {
    let id_field = opt_nonempty_str(obj, "idField").unwrap_or_else(|| "id".to_owned());
    let parent_field = opt_nonempty_str(obj, "parentField").unwrap_or_else(|| "parent".to_owned());
    let value_field = opt_nonempty_str(obj, "valueField").unwrap_or_else(|| "value".to_owned());
    let label_field = opt_nonempty_str(obj, "labelField").unwrap_or_else(|| id_field.clone());

    let mut rows = Vec::with_capacity(raw_data.len());
    let mut seen_ids = HashSet::new();
    for item in raw_data {
        let Some(row) = item.as_object() else {
            spec.dropped_rows += 1;
            continue;
        };
        let Some(id) = value_as_label(row.get(&id_field)) else {
            spec.dropped_rows += 1;
            continue;
        };
        if !seen_ids.insert(id.clone()) {
            spec.dropped_rows += 1;
            continue;
        }
        let mut clean_row = row.clone();
        clean_row.insert(id_field.clone(), Value::String(id.clone()));
        if let Some(val) = value_as_finite_f64(row.get(&value_field)) {
            if val < 0.0 {
                spec.dropped_rows += 1;
                continue;
            }
            clean_row.insert(value_field.clone(), Value::from(val));
        }
        if clean_row.get(&label_field).is_none() {
            clean_row.insert(label_field.clone(), Value::String(id));
        }
        rows.push(Value::Object(clean_row));
    }

    if rows.is_empty() {
        return Err(format!("矩形树图缺少有效节点数据（需包含 {id_field} 字段）"));
    }
    spec.id_field = Some(id_field);
    spec.parent_field = Some(parent_field);
    spec.value_field = Some(value_field);
    spec.label_field = Some(label_field);
    spec.x_scale_type = "none".to_owned();
    spec.original_point_count = rows.len();
    spec.rendered_point_count = rows.len();
    spec.data = rows;
    if spec.dropped_rows > 0 {
        spec.warnings
            .push(format!("已忽略 {} 条无效或重复 ID 的树节点", spec.dropped_rows));
    }
    Ok(spec)
}

/// Parses, validates, cleans, downsamples (> 500 points/series), and precomputes domains
/// for a declarative chart JSON specification.
#[must_use]
pub fn prepare_chart_spec(raw_json: &str) -> PreparedChartSpec {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return PreparedChartSpec {
            ok: false,
            error: Some("图表 JSON 内容为空".to_owned()),
            spec: None,
        };
    }
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(val) => val,
        Err(err) => {
            return PreparedChartSpec {
                ok: false,
                error: Some(format!("图表 JSON 解析失败: {err}")),
                spec: None,
            };
        }
    };
    let Some(obj) = parsed.as_object() else {
        return PreparedChartSpec {
            ok: false,
            error: Some("图表规范顶层必须为 JSON 对象".to_owned()),
            spec: None,
        };
    };
    let Some(raw_type) = opt_nonempty_str(obj, "chartType").or_else(|| opt_nonempty_str(obj, "type"))
    else {
        return PreparedChartSpec {
            ok: false,
            error: Some("缺少图表类型字段 chartType".to_owned()),
            spec: None,
        };
    };
    let chart_type = match ChartType::from_str(&raw_type) {
        Ok(ct) => ct,
        Err(err) => {
            return PreparedChartSpec {
                ok: false,
                error: Some(err.to_string()),
                spec: None,
            };
        }
    };
    let Some(raw_data) = obj.get("data").and_then(Value::as_array) else {
        return PreparedChartSpec {
            ok: false,
            error: Some("缺少数据数组字段 data".to_owned()),
            spec: None,
        };
    };

    let options = obj
        .get("options")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let base = NormalizedChartSpec {
        chart_type,
        title: opt_nonempty_str(obj, "title"),
        subtitle: opt_nonempty_str(obj, "subtitle"),
        options,
        ..NormalizedChartSpec::default()
    };

    let result = match chart_type {
        ChartType::Bar | ChartType::Line | ChartType::Area => {
            prepare_cartesian_chart(chart_type, obj, raw_data, base)
        }
        ChartType::Pie => prepare_pie_chart(obj, raw_data, base),
        ChartType::Sankey => prepare_sankey_chart(obj, raw_data, base),
        ChartType::Treemap => prepare_treemap_chart(obj, raw_data, base),
    };

    match result {
        Ok(spec) => PreparedChartSpec {
            ok: true,
            error: None,
            spec: Some(spec),
        },
        Err(error) => PreparedChartSpec {
            ok: false,
            error: Some(error),
            spec: None,
        },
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
