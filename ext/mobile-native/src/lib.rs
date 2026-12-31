//! NSH native module providing mobile E2EE sessions, link validation, and QR decoding.

mod apk;
mod cache;
mod canvas_engine;
mod connection;
mod lan_discovery;
mod pet_engine;
mod qr;
mod remote_client;
mod session;
mod snapshot_engine;
mod terminal_engine;
mod text_engine;

pub use apk::{ApkDownloadProgress, ApkRelease};
pub(crate) use remote_client::{shared_runtime_handle, shared_tls_config};
pub use remote_client::{
    NativeRemoteClient, PairingClientConfig, RemoteActiveRoute, RemoteBinding, RemoteEvent,
    RemoteEventKind, RemoteWorkspaceContext, RpcReplyValue, WorkspaceClientConfig,
};
pub use session::{RemoteNotice, SessionAbortSignal};

use image::codecs::jpeg::JpegEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, Rgb, RgbImage};
use nsh_core::element::{JsHost, JsIn, JsOwned, PropError, TsTypes};
use nsh_core::prelude::*;
use serde_json::{Value, json};
use session::js_err;
use std::borrow::Cow;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use avaloon_protocol::{
    PairLink, PairToken, RemoteLink, base64_encode, build_client_ws_url, parse_pair_link,
    parse_pair_token, parse_remote_link, random_hex, valid_short_code, validate_redeem_bundle,
    validate_relay_host,
};

/// A picker object URL resolved in its originating VM. Cloning ImageData shares its bytes.
pub struct PickedBlob {
    url: String,
    bytes: Option<nsh_core::ImageData>,
}

impl JsValue for PickedBlob {
    fn ts_type(types: &mut TsTypes) -> String {
        String::ts_type(types)
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        let url = String::from_js(value)?;
        let bytes = value.host().image_blob(&url).map(|(_, bytes)| bytes);
        Ok(Self { url, bytes })
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        self.url.to_js(host)
    }
}

/// Single-file limit for picked non-media attachments and thumbnail generation (8 MiB).
const MAX_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
/// Single-file limit for picked audio/video media attachments (50 MiB).
pub(crate) const MAX_MEDIA_ATTACHMENT_BYTES: usize = 50 * 1024 * 1024;

pub(crate) fn media_ext_for_mime(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next().unwrap_or(mime).trim();
    match base.to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Some("m4a"),
        "audio/aac" | "audio/x-aac" => Some("aac"),
        "audio/ogg" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "video/mp4" | "video/x-m4v" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/quicktime" => Some("mov"),
        "video/x-matroska" => Some("mkv"),
        _ => None,
    }
}

pub(crate) fn is_media_filename(name: &str) -> bool {
    let Some(ext) = Path::new(name).extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp3"
            | "wav"
            | "m4a"
            | "aac"
            | "ogg"
            | "opus"
            | "flac"
            | "mp4"
            | "m4v"
            | "webm"
            | "mov"
            | "mkv"
    )
}

pub(crate) fn is_media_attachment(name: &str, mime: &str) -> bool {
    media_ext_for_mime(mime).is_some() || is_media_filename(name)
}

pub(crate) fn max_attachment_bytes_for(name: &str, mime: &str) -> usize {
    if is_media_attachment(name, mime) {
        MAX_MEDIA_ATTACHMENT_BYTES
    } else {
        MAX_ATTACHMENT_BYTES
    }
}

pub(crate) fn attachment_size_limit_error(name: &str, mime: &str) -> &'static str {
    if is_media_attachment(name, mime) {
        "单个媒体附件不能超过 50 MB，请重新选择"
    } else {
        "单个附件不能超过 8 MB，请重新选择"
    }
}
/// Maximum accepted pixel count before allocating a decoded pixel buffer (16 MP).
const MAX_THUMBNAIL_INPUT_PIXELS: u64 = 16_000_000;
/// Maximum accepted width or height in pixels for thumbnail decoding.
const MAX_THUMBNAIL_INPUT_EDGE: u32 = 16_384;
/// Maximum internal image decoder allocation budget (64 MiB).
const MAX_THUMBNAIL_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
/// Minimum clamped target edge for thumbnail generation.
const MIN_THUMBNAIL_DIMENSION: u32 = 32;
/// Default target edge when callers pass `0`.
const DEFAULT_THUMBNAIL_DIMENSION: u32 = 224;
/// Maximum clamped target edge for thumbnail generation.
const MAX_THUMBNAIL_DIMENSION: u32 = 512;
/// JPEG quality balancing crisp composer thumbnails against memory footprint.
const THUMBNAIL_JPEG_QUALITY: u8 = 78;
/// Hard upper bound on encoded thumbnail byte length (64 KiB).
const MAX_THUMBNAIL_OUTPUT_BYTES: usize = 64 * 1024;

fn detect_thumbnail_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        if bytes.len() < 24 {
            return None;
        }
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if !thumbnail_dimensions_allowed(w, h) {
            return None;
        }
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else {
        None
    }
}

fn thumbnail_dimensions_allowed(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_THUMBNAIL_INPUT_EDGE
        && height <= MAX_THUMBNAIL_INPUT_EDGE
        && u64::from(width).saturating_mul(u64::from(height)) <= MAX_THUMBNAIL_INPUT_PIXELS
}

fn flatten_rgba_to_rgb(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut rgb = RgbImage::new(w, h);
    for (x, y, px) in rgba.enumerate_pixels() {
        let [r, g, b, a] = px.0;
        let alpha = u16::from(a);
        let inv = 255 - alpha;
        let blend = |c: u8| ((u16::from(c) * alpha + 255 * inv) / 255) as u8;
        rgb.put_pixel(x, y, Rgb([blend(r), blend(g), blend(b)]));
    }
    rgb
}

fn encode_jpeg_thumbnail(rgb: &RgbImage) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, THUMBNAIL_JPEG_QUALITY);
    encoder.encode_image(rgb).ok()?;
    (!out.is_empty() && out.len() <= MAX_THUMBNAIL_OUTPUT_BYTES).then_some(out)
}

/// Decodes a PNG or JPEG image within strict size/pixel limits and returns a compact data URL.
fn image_thumbnail_data_url(bytes: &[u8], max_dimension: u32) -> Option<String> {
    if bytes.is_empty() || bytes.len() > MAX_ATTACHMENT_BYTES {
        return None;
    }
    let format = detect_thumbnail_format(bytes)?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_THUMBNAIL_INPUT_EDGE);
    limits.max_image_height = Some(MAX_THUMBNAIL_INPUT_EDGE);
    limits.max_alloc = Some(MAX_THUMBNAIL_DECODE_ALLOC_BYTES);

    let mut header_reader = ImageReader::with_format(Cursor::new(bytes), format);
    header_reader.limits(limits.clone());
    let (w, h) = header_reader.into_dimensions().ok()?;
    if !thumbnail_dimensions_allowed(w, h) {
        return None;
    }

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let decoded = DynamicImage::from_decoder(decoder).ok()?;

    let target = if max_dimension == 0 {
        DEFAULT_THUMBNAIL_DIMENSION
    } else {
        max_dimension.clamp(MIN_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION)
    };
    let mut thumb = if w > target || h > target {
        decoded.thumbnail(target, target)
    } else {
        decoded
    };
    thumb.apply_orientation(orientation);

    if thumb.color().has_alpha() {
        let mut png_out = Vec::new();
        if thumb
            .write_to(&mut Cursor::new(&mut png_out), ImageFormat::Png)
            .is_ok()
            && !png_out.is_empty()
            && png_out.len() <= MAX_THUMBNAIL_OUTPUT_BYTES
        {
            return Some(format!("data:image/png;base64,{}", base64_encode(&png_out)));
        }
        let rgb = flatten_rgba_to_rgb(&thumb);
        let jpg = encode_jpeg_thumbnail(&rgb)?;
        return Some(format!("data:image/jpeg;base64,{}", base64_encode(&jpg)));
    }

    let rgb = thumb.to_rgb8();
    let jpg = encode_jpeg_thumbnail(&rgb)?;
    Some(format!("data:image/jpeg;base64,{}", base64_encode(&jpg)))
}

/// Validated pairing link object returned across the JS boundary.
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct PairLinkObj {
    /// Target host PC identifier.
    pub pc: String,
    /// Relay WebSocket base URL.
    pub url: String,
    /// Hex-encoded 32-byte relay client ticket.
    pub tk: String,
    /// Hex-encoded 16-byte one-time pairing invite token.
    pub invite: String,
}

impl From<PairLink> for PairLinkObj {
    fn from(link: PairLink) -> Self {
        Self {
            pc: link.pc,
            url: link.url,
            tk: link.tk,
            invite: link.invite,
        }
    }
}

/// Resolved cache storage roots for mobile native files (offline cache and APK releases).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheRoots {
    /// Preferred cache root (`System.paths.cache_dir` or `nsh_core::cache_dir()`),
    /// falling back to `System.data_dir` when disk caching is unavailable.
    pub(crate) primary: PathBuf,
    /// Legacy `System.data_dir` root when distinct from `primary`, used for one-time migration
    /// and cleanup of previously persisted cache or APK artifacts.
    pub(crate) legacy_data_dir: Option<PathBuf>,
}

impl CacheRoots {
    pub(crate) fn from_dirs(
        cache_dir: Option<PathBuf>,
        data_dir: Option<PathBuf>,
    ) -> Result<Self, JsError> {
        let cache_dir = non_empty_path(cache_dir);
        let data_dir = non_empty_path(data_dir);
        match (cache_dir, data_dir) {
            (Some(primary), Some(data)) => {
                let legacy_data_dir =
                    (normalize_path(&primary) != normalize_path(&data)).then_some(data);
                Ok(Self {
                    primary,
                    legacy_data_dir,
                })
            }
            (Some(primary), None) | (None, Some(primary)) => Ok(Self {
                primary,
                legacy_data_dir: None,
            }),
            (None, None) => Err(session::js_err_code(
                "ERR_STORAGE_UNAVAILABLE",
                "无法打开手机存储",
            )),
        }
    }
}

fn non_empty_path(path: Option<PathBuf>) -> Option<PathBuf> {
    path.filter(|dir| !dir.as_os_str().is_empty())
}

static HEADLESS_CACHE_DIR: OnceLock<tempfile::TempDir> = OnceLock::new();

fn headless_cache_dir() -> PathBuf {
    HEADLESS_CACHE_DIR
        .get_or_init(|| tempfile::tempdir().expect("headless cache tempdir"))
        .path()
        .to_path_buf()
}

/// Resolves the preferred cache root and optional distinct legacy `data_dir` from `System`.
///
/// In headless test environments where `System.paths.cache_dir`, `nsh_core::cache_dir()`,
/// and `System.data_dir` are all `None`, falls back to a process-scoped temporary directory.
pub(crate) fn resolve_cache_roots(sys: &System) -> Result<CacheRoots, JsError> {
    let cache_dir = non_empty_path(sys.paths.cache_dir.clone()).or_else(nsh_core::cache_dir);
    let data_dir = non_empty_path(sys.data_dir.clone());
    if cache_dir.is_none() && data_dir.is_none() {
        return Ok(CacheRoots {
            primary: headless_cache_dir(),
            legacy_data_dir: None,
        });
    }
    CacheRoots::from_dirs(cache_dir, data_dir)
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    path.components().collect()
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let normalized = normalize_path(path);
    let mut suffix = Vec::new();
    let mut current = normalized.as_path();
    loop {
        if let Ok(canonical) = fs::canonicalize(current) {
            let mut out = canonical;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = current.file_name() else {
            return normalized;
        };
        suffix.push(name.to_os_string());
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent,
            _ => return normalized,
        }
    }
}

/// Returns whether `a` and `b` refer to the same directory lexically or after resolving symlinks.
pub(crate) fn same_path_on_disk(a: &Path, b: &Path) -> bool {
    normalize_path(a) == normalize_path(b)
        || canonicalize_best_effort(a) == canonicalize_best_effort(b)
}

fn qr_js_err(err: anyhow::Error) -> JsError {
    let msg = err.to_string();
    let code = if msg.contains("二维码图片过大") {
        "ERR_QR_TOO_LARGE"
    } else if msg.contains("未识别到二维码") {
        "ERR_QR_NOT_FOUND"
    } else {
        "ERR_INVALID_ARGUMENT"
    };
    session::js_err_code(code, msg)
}

fn read_android_share(cache: &Path, path: &Path) -> anyhow::Result<String> {
    use std::io::Read;

    // NSH stores shares beside cache/nsh, outside the VM's cache/nsh/<app id>.
    let root = cache
        .parent()
        .filter(|dir| dir.ends_with("nsh"))
        .and_then(Path::parent)
        .ok_or_else(|| anyhow::anyhow!("无法定位分享目录"))?
        .canonicalize()?
        .join("nsh-shared-files");
    let file = path.canonicalize()?;
    anyhow::ensure!(file.starts_with(root) && file.is_file(), "分享路径无效");
    let mut text = String::new();
    fs::File::open(file)?
        .take(100_001)
        .read_to_string(&mut text)?;
    anyhow::ensure!(text.len() <= 100_000, "分享文件过大");
    Ok(text)
}

fn normalize_pair_token_input(input: &str) -> Cow<'_, str> {
    let trimmed = input.trim();
    if let Some(prefix) = trimmed.get(..9)
        && prefix.eq_ignore_ascii_case("avaloon1:")
        && let Some((host, code)) = trimmed[9..].split_once('#')
    {
        return Cow::Owned(format!("avaloon1:{host}#{}", code.to_ascii_uppercase()));
    }
    if trimmed
        .get(..14)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("avaloon://pair"))
        && matches!(trimmed.as_bytes().get(14), None | Some(b'?'))
    {
        return Cow::Owned(format!("avaloon://pair{}", &trimmed[14..]));
    }
    if trimmed
        .get(..15)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("avaloon1-lan://"))
    {
        return Cow::Owned(format!("avaloon1-lan://{}", &trimmed[15..]));
    }
    Cow::Borrowed(trimmed)
}

fn url_host_with_port(raw: &str) -> String {
    let Ok(url) = url::Url::parse(raw) else {
        return String::new();
    };
    let Some(host) = url.host_str() else {
        return String::new();
    };
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// Native mobile helpers for CSPRNG, base64, link parsing, relay URLs, and QR decoding.
#[module]
pub struct MobileNative;

#[module]
impl MobileNative {
    /// Reads a UTF-8 file copied by Android's NSH share receiver.
    pub async fn read_android_shared_text(sys: System, path: String) -> Result<String, JsError> {
        let cache = sys
            .paths
            .cache_dir
            .filter(|_| cfg!(target_os = "android"))
            .ok_or_else(|| js_err("无法定位分享目录"))?;
        blocking(move || read_android_share(&cache, Path::new(&path)))
            .await
            .map_err(js_err)?
            .map_err(js_err)
    }

    /// Probes the local network and returns peers seen in the last 45 seconds.
    pub async fn discover_lan_peers() -> Result<Vec<lan_discovery::LanDiscoveredPeer>, JsError> {
        blocking(lan_discovery::discover)
            .await
            .map_err(js_err)?
            .map_err(session::io_js_err)
    }

    /// Fetches and validates the Android release manifest (`404` returns `null`).
    pub async fn check_apk_update(
        sys: System,
        signal: Option<SessionAbortSignal>,
    ) -> Result<Option<ApkRelease>, JsError> {
        apk::check_apk_update(sys, signal).await
    }

    /// Streams a validated Android APK release to private storage with progress and cancellation.
    pub async fn download_apk(
        sys: System,
        url: String,
        #[args(progress)] on_progress: Option<Callback<ApkDownloadProgress>>,
        signal: Option<SessionAbortSignal>,
    ) -> Result<(), JsError> {
        apk::download_apk(sys, url, on_progress, signal).await
    }

    /// Removes the per-PC native offline cache directory on the blocking pool.
    pub async fn clear_offline_cache(sys: System, pc: String) -> Result<(), JsError> {
        let roots = resolve_cache_roots(&sys)?;
        blocking(move || cache::clear_pc_cache_roots(&roots, &pc))
            .await
            .map_err(js_err)?
            .map_err(cache::cache_js_err)
    }

    /// Opens the downloaded release in Android's installer.
    pub async fn install_apk(sys: System) -> Result<(), JsError> {
        open_path(apk::path(&sys)?)
            .await
            .map_err(|e| session::js_err_code("ERR_STORAGE_UNAVAILABLE", e))
    }

    /// Generates `byte_len` OS-random bytes encoded as lowercase hex.
    pub fn random_hex(byte_len: u32) -> Result<String, JsError> {
        random_hex(byte_len as usize).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("无效") {
                session::js_err_code("ERR_INVALID_ARGUMENT", msg)
            } else {
                js_err(msg)
            }
        })
    }

    /// Encodes raw bytes as canonical standard base64.
    pub fn base64_encode(bytes: Vec<u8>) -> String {
        base64_encode(&bytes)
    }

    /// Returns whether the picked image fits within renderer dimension limits before previewing.
    pub fn is_picked_image_previewable(source: PickedBlob) -> bool {
        // Workaround for NSH upstream defect: NSH's image renderer does not cap or downsample
        // oversized picked blobs (>16 MP or >16,384 px) before texture upload.
        // TODO(longbridge/nsh): remove once NSH enforces safe image decode limits natively.
        source
            .bytes
            .and_then(|bytes| nsh_core::picker::image_size(&bytes))
            .is_some_and(|size| {
                thumbnail_dimensions_allowed(size.width.0 as u32, size.height.0 as u32)
            })
    }

    /// Returns whether `code` is a valid 6-character pairing short code.
    pub fn is_valid_short_code(code: String) -> bool {
        valid_short_code(&code)
    }

    /// Validates and trims a relay `host[:port]` string entered for short-code pairing.
    pub fn validate_relay_host(host: String) -> Result<String, JsError> {
        validate_relay_host(&host)
            .map(str::to_owned)
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Parses and validates an `avaloon://pair` or `avaloon://open` deep link.
    pub fn parse_remote_link(input: String) -> Result<Value, JsError> {
        parse_remote_link(&input)
            .map(|link| link.to_json())
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Parses and validates an `avaloon://pair` deep link, rejecting notification links.
    pub fn parse_pair_link(input: String) -> Result<PairLinkObj, JsError> {
        parse_pair_link(&input)
            .map(PairLinkObj::from)
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Parses and validates a unified pairing token (`avaloon1:<host>#<code>`,
    /// `avaloon://pair?...`, or `avaloon1-lan://...`).
    pub fn parse_pair_token(input: String) -> Result<Value, JsError> {
        let normalized = normalize_pair_token_input(&input);
        let token = parse_pair_token(&normalized)
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))?;
        Ok(match token {
            PairToken::ShortCode { host, code } => json!({
                "kind": "short_code",
                "host": host,
                "code": code,
            }),
            PairToken::Link(link) => {
                let host = url_host_with_port(&link.url);
                json!({
                    "kind": "pair_link",
                    "host": host,
                    "link": {
                        "pc": link.pc,
                        "url": link.url,
                        "tk": link.tk,
                        "invite": link.invite,
                    },
                })
            }
            PairToken::Lan {
                host,
                port,
                pc,
                tk,
                invite,
            } => json!({
                "kind": "lan",
                "host": host,
                "port": port,
                "pc": pc,
                "tk": tk,
                "invite": invite,
                "endpoint": format!("ws://{host}:{port}/ws"),
            }),
        })
    }

    /// Formats and validates a `PairLink` or `NotificationLink` into an `avaloon://` URI.
    pub fn format_remote_link(link: Value) -> Result<String, JsError> {
        RemoteLink::format_json(&link).map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Builds the relay WebSocket URL for a mobile client connection.
    pub fn build_client_ws_url(url: String, pc: String, conn: String) -> Result<String, JsError> {
        build_client_ws_url(&url, &pc, &conn)
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Builds a direct client URL without credentials.
    pub fn build_direct_client_ws_url(
        url: String,
        pc: String,
        conn: String,
    ) -> Result<String, JsError> {
        avaloon_protocol::build_direct_client_ws_url(&url, &pc, &conn)
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Validates a relay `/pair` JSON bundle against `host` and returns a pairing link.
    pub fn validate_redeem_bundle(host: String, bundle: Value) -> Result<PairLinkObj, JsError> {
        validate_redeem_bundle(&host, &bundle)
            .map(PairLinkObj::from)
            .map_err(|e| session::js_err_code("ERR_INVALID_ARGUMENT", e))
    }

    /// Decodes a PNG or JPEG QR code image on the blocking pool and validates the pair link.
    pub async fn decode_qr_pair_link(bytes: Vec<u8>) -> Result<PairLinkObj, JsError> {
        blocking(move || qr::decode_qr_pair_link_sync(&bytes))
            .await
            .map_err(js_err)?
            .map(PairLinkObj::from)
            .map_err(qr_js_err)
    }

    /// Decodes a `data:image/(jpeg|png);base64,...` QR code data URL on the blocking pool and validates the pair link.
    pub async fn decode_qr_pair_link_data_url(data_url: String) -> Result<PairLinkObj, JsError> {
        blocking(move || Self::decode_qr_pair_link_data_url_sync(&data_url))
            .await
            .map_err(js_err)?
            .map(PairLinkObj::from)
            .map_err(qr_js_err)
    }

    fn decode_qr_pair_link_data_url_sync(data_url: &str) -> anyhow::Result<PairLink> {
        const MAX_QR_BASE64_BYTES: usize = 4 * qr::MAX_QR_FILE_BYTES.div_ceil(3);
        let encoded = data_url
            .strip_prefix("data:image/jpeg;base64,")
            .or_else(|| data_url.strip_prefix("data:image/png;base64,"))
            .ok_or_else(|| anyhow::anyhow!("请选择 PNG 或 JPEG 格式的二维码"))?;
        anyhow::ensure!(encoded.len() <= MAX_QR_BASE64_BYTES, "二维码图片过大");
        let bytes = avaloon_protocol::base64_decode_canonical(encoded)?;
        qr::decode_qr_pair_link_sync(&bytes)
    }

    /// Generates a bounded thumbnail data URL for a PNG or JPEG image on the blocking pool.
    ///
    /// Returns `None` when the input cannot be decoded or exceeds pixel/allocation limits.
    pub async fn image_thumbnail(
        bytes: Vec<u8>,
        max_dimension: u32,
    ) -> Result<Option<String>, JsError> {
        blocking(move || image_thumbnail_data_url(&bytes, max_dimension))
            .await
            .map_err(js_err)
    }
}

#[native_module("avaloon-mobile-native")]
fn native(registry: &mut Registry) {
    registry.module::<MobileNative>();
    registry.module::<canvas_engine::CanvasEngine>();
    registry.module::<text_engine::TextEngine>();
    registry.module::<snapshot_engine::SnapshotEngine>();
    registry.module::<terminal_engine::TerminalKeyEncoder>();
    registry.class::<cache::NativeOfflineCache>();
    registry.class::<remote_client::NativeRemoteClient>();
    registry.class::<text_engine::DiffIndex>();
    registry.class::<text_engine::SkillCatalog>();
    registry.class::<snapshot_engine::FederationSnapshotStore>();
    registry.class::<terminal_engine::TerminalClientEngine>();
    registry.class::<pet_engine::PetSimulationEngine>();
    registry.class::<canvas_engine::CanvasStageEngine>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_share_only_reads_bounded_text_from_the_share_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("nsh/app");
        let dir = tmp.path().join("nsh-shared-files/id");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("message.log");
        fs::write(&file, "分享内容").unwrap();
        assert_eq!(read_android_share(&cache, &file).unwrap(), "分享内容");
        fs::write(tmp.path().join("private.txt"), "private").unwrap();
        assert!(read_android_share(&cache, &dir.join("../../private.txt")).is_err());
        fs::write(&file, [0xff]).unwrap();
        assert!(read_android_share(&cache, &file).is_err());
        fs::write(&file, vec![b'a'; 100_001]).unwrap();
        assert!(read_android_share(&cache, &file).is_err());
    }
}
