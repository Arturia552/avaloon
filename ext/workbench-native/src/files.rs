use crate::state::{State, field, id};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, Rgb, RgbImage,
    codecs::jpeg::JpegEncoder, metadata::Orientation,
};
use nsh_core::prelude::{JsError, JsObject, PropEnum, blocking, module};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs,
    io::{BufRead, BufReader, Cursor, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

/// Entry kind returned by [`SourceFiles::list`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, PropEnum)]
pub enum SourceKind {
    /// Directory containing child entries.
    Directory,
    /// Regular source file.
    #[default]
    File,
}

/// Directory entry inside a canonicalized repository returned by [`SourceFiles::list`].
#[derive(Clone, Debug, Default, JsObject)]
#[non_exhaustive]
pub struct SourceEntry {
    /// UTF-8 entry basename.
    pub name: String,
    /// Forward-slash repository-relative path.
    pub path: String,
    /// Whether this entry is a directory or regular file.
    pub kind: SourceKind,
}

fn source_path(root: &Path, relative: &Path) -> Result<(PathBuf, PathBuf)> {
    ensure!(root.is_absolute(), "仓库根目录必须是绝对路径");
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
        "需要仓库内的相对路径: {}",
        relative.display()
    );
    let top = crate::project::git(root, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法定位仓库 {}", root.display()))?;
    let root = fs::canonicalize(root)?;
    ensure!(fs::canonicalize(top)? == root, "请选择仓库根目录");
    let target = fs::canonicalize(root.join(relative))
        .with_context(|| format!("无法访问仓库路径 {}", relative.display()))?;
    ensure!(
        target.starts_with(&root),
        "路径位于仓库外: {}",
        relative.display()
    );
    Ok((root, target))
}

fn list_source_directory(root: &Path, relative: &Path) -> Result<Vec<SourceEntry>> {
    let (root, dir) = source_path(root, relative)?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).with_context(|| format!("无法读取目录 {}", dir.display()))?
    {
        let entry = entry?;
        let mut ty = entry.file_type()?;
        if ty.is_symlink() {
            let target = match fs::canonicalize(entry.path()) {
                Ok(target) if target.starts_with(&root) => target,
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(e).with_context(|| format!("无法解析 {}", entry.path().display()));
                }
            };
            ty = fs::metadata(target)?.file_type();
        }
        let kind = if ty.is_dir() {
            SourceKind::Directory
        } else if ty.is_file() {
            SourceKind::File
        } else {
            continue;
        };
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("文件名不是有效的 UTF-8"))?;
        let path = relative.join(&name);
        let path = path
            .to_str()
            .context("无效的仓库相对路径")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        entries.push(SourceEntry { name, path, kind });
    }
    entries.sort_unstable_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

/// Maximum source file size served by `/files/read` and `SourceFiles::read` (2 MiB).
pub(crate) const MAX_SOURCE_READ_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) fn read_source_file(root: &Path, relative: &Path) -> Result<String> {
    let (_, file) = source_path(root, relative)?;
    let meta = fs::metadata(&file)?;
    ensure!(meta.is_file(), "不是普通文件: {}", relative.display());
    ensure!(
        meta.len() <= MAX_SOURCE_READ_BYTES,
        "源码文件超过 2 MiB 上限: {}",
        relative.display()
    );
    fs::read_to_string(file).with_context(|| format!("无法读取源码文件 {}", relative.display()))
}

pub(crate) fn list_directory_json(root: &Path, relative: &Path) -> Result<Value> {
    let entries = list_source_directory(root, relative)?;
    Ok(json!(
        entries
            .into_iter()
            .map(|entry| {
                json!({
                    "name": entry.name,
                    "path": entry.path,
                    "kind": match entry.kind {
                        SourceKind::Directory => "directory",
                        SourceKind::File => "file",
                    },
                })
            })
            .collect::<Vec<_>>()
    ))
}

pub(crate) fn read_file_json(root: &Path, relative: &Path) -> Result<Value> {
    Ok(Value::String(read_source_file(root, relative)?))
}

fn source_files_js_err(err: anyhow::Error) -> JsError {
    let msg = format!("{err:#}");
    let code = if msg.contains("路径位于仓库外") {
        Some("ERR_NOT_AUTHORIZED")
    } else if msg.contains("仓库根目录必须是绝对路径")
        || msg.contains("需要仓库内的相对路径")
        || msg.contains("请选择仓库根目录")
        || msg.contains("不是普通文件")
        || msg.contains("超过 2 MiB")
        || msg.contains("不是有效的 UTF-8")
        || msg.contains("无效的仓库相对路径")
    {
        Some("ERR_INVALID_ARGUMENT")
    } else {
        err.chain().find_map(|cause| {
            let io_err = cause.downcast_ref::<std::io::Error>()?;
            match io_err.kind() {
                std::io::ErrorKind::NotFound => Some("ENOENT"),
                std::io::ErrorKind::PermissionDenied => Some("EACCES"),
                std::io::ErrorKind::InvalidInput => Some("EINVAL"),
                _ => None,
            }
        })
    };
    match code {
        Some(code) => JsError::Error(msg).with_code(code),
        None => JsError::Error(msg),
    }
}

/// Sandboxed repository directory listing and source file reader.
#[module]
pub struct SourceFiles;

#[module]
impl SourceFiles {
    /// Lists entries inside a canonicalized repository relative directory.
    pub async fn list(root: String, path: String) -> Result<Vec<SourceEntry>, JsError> {
        blocking(move || list_source_directory(Path::new(&root), Path::new(&path)))
            .await
            .map_err(|e| JsError::Error(e.to_string()))?
            .map_err(source_files_js_err)
    }

    /// Reads a UTF-8 source file inside a canonicalized repository root.
    pub async fn read(root: String, path: String) -> Result<String, JsError> {
        blocking(move || read_source_file(Path::new(&root), Path::new(&path)))
            .await
            .map_err(|e| JsError::Error(e.to_string()))?
            .map_err(source_files_js_err)
    }
}

/// Default thumbnail edge when callers pass 0.
const DEFAULT_THUMBNAIL_DIMENSION: u32 = 240;
/// Maximum accepted input size for thumbnail generation (8 MiB, matching single-file limit).
const MAX_THUMBNAIL_INPUT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum accepted pixel count before decoding a thumbnail (32 MP).
const MAX_THUMBNAIL_INPUT_PIXELS: u64 = 32_000_000;
/// Maximum accepted width or height in pixels for thumbnail decoding.
const MAX_THUMBNAIL_INPUT_EDGE: u32 = 16_384;
/// Maximum internal image decoder allocation budget (128 MiB).
const MAX_THUMBNAIL_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// Minimum clamped target edge for thumbnail generation.
const MIN_THUMBNAIL_DIMENSION: u32 = 32;
/// Maximum clamped target edge for thumbnail generation.
const MAX_THUMBNAIL_DIMENSION: u32 = 1024;
/// JPEG quality balancing crisp previews against memory and bandwidth footprint.
const THUMBNAIL_JPEG_QUALITY: u8 = 78;
/// Soft upper bound for keeping alpha thumbnails as PNG before falling back to white-bg JPEG.
const MAX_THUMBNAIL_PNG_BYTES: usize = 64 * 1024;
/// Hard upper bound on encoded JPEG thumbnail byte length.
const MAX_THUMBNAIL_OUTPUT_BYTES: usize = 256 * 1024;

/// Compact image thumbnail with sniffed filename, MIME type and data URL.
#[derive(Clone, Debug, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct ImageThumbnail {
    /// Generated filename with sniffed extension (for example `"pasted.png"`).
    pub name: String,
    /// Sniffed MIME type of the source image (for example `"image/png"`).
    pub mime: String,
    /// Encoded `data:image/...;base64,...` thumbnail URL.
    pub data_url: String,
}

fn sniff_image_format(bytes: &[u8]) -> Option<(ImageFormat, &'static str, &'static str)> {
    match image::guess_format(bytes).ok()? {
        ImageFormat::Png => Some((ImageFormat::Png, "png", "image/png")),
        ImageFormat::Jpeg => Some((ImageFormat::Jpeg, "jpg", "image/jpeg")),
        ImageFormat::Gif => Some((ImageFormat::Gif, "gif", "image/gif")),
        ImageFormat::Bmp => Some((ImageFormat::Bmp, "bmp", "image/bmp")),
        ImageFormat::WebP => Some((ImageFormat::WebP, "webp", "image/webp")),
        _ => None,
    }
}

fn thumbnail_decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_THUMBNAIL_INPUT_EDGE);
    limits.max_image_height = Some(MAX_THUMBNAIL_INPUT_EDGE);
    limits.max_alloc = Some(MAX_THUMBNAIL_DECODE_ALLOC_BYTES);
    limits
}

pub fn image_mime(p: &Path) -> Option<&'static str> {
    Some(
        match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            "webp" => "image/webp",
            _ => return None,
        },
    )
}
pub fn audio_mime(p: &Path) -> Option<&'static str> {
    Some(
        match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp3" => "audio/mpeg",
            "wav" => "audio/wav",
            "m4a" => "audio/mp4",
            "aac" => "audio/aac",
            "ogg" => "audio/ogg",
            "opus" => "audio/opus",
            "flac" => "audio/flac",
            _ => return None,
        },
    )
}
pub fn video_mime(p: &Path) -> Option<&'static str> {
    Some(
        match p.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" => "video/mp4",
            "webm" => "video/webm",
            "mov" => "video/quicktime",
            "mkv" => "video/x-matroska",
            _ => return None,
        },
    )
}
pub fn media_mime(p: &Path) -> Option<&'static str> {
    audio_mime(p).or_else(|| video_mime(p))
}
pub fn media_ext_for_mime(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Some("m4a"),
        "audio/aac" | "audio/x-aac" => Some("aac"),
        "audio/ogg" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/quicktime" => Some("mov"),
        "video/x-matroska" | "video/matroska" => Some("mkv"),
        _ => None,
    }
}
pub(crate) fn is_media_mime(mime: &str) -> bool {
    mime.starts_with("audio/") || mime.starts_with("video/")
}
pub(crate) fn canonical_media_ext(path: &Path, mime: &str) -> &'static str {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "mp3" => return "mp3",
            "wav" => return "wav",
            "m4a" => return "m4a",
            "aac" => return "aac",
            "ogg" => return "ogg",
            "opus" => return "opus",
            "flac" => return "flac",
            "mp4" => return "mp4",
            "m4v" => return "m4v",
            "webm" => return "webm",
            "mov" => return "mov",
            "mkv" => return "mkv",
            _ => {}
        }
    }
    media_ext_for_mime(mime).unwrap_or("bin")
}
fn has_iso_bmff_ftyp(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    box_size == 1 || box_size >= 12
}
fn has_mpeg_audio_header(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"ID3") {
        return true;
    }
    let trimmed = bytes
        .iter()
        .position(|&b| b != 0)
        .filter(|&offset| offset <= 64)
        .map_or(bytes, |offset| &bytes[offset..]);
    trimmed.len() >= 2
        && trimmed[0] == 0xFF
        && (trimmed[1] & 0xE0) == 0xE0
        && (trimmed[1] & 0x18) != 0x08
        && (trimmed[1] & 0x06) != 0x00
}
pub fn validate_media_header(bytes: &[u8], name: &Path) -> Result<&'static str> {
    let mime = media_mime(name).with_context(|| format!("不支持的音视频格式 {}", name.display()))?;
    ensure!(!bytes.is_empty(), "附件内容为空");
    let valid = match mime {
        "audio/mpeg" => has_mpeg_audio_header(bytes),
        "audio/wav" => {
            bytes.len() >= 12
                && (&bytes[0..4] == b"RIFF" || &bytes[0..4] == b"RF64")
                && &bytes[8..12] == b"WAVE"
        }
        "audio/mp4" | "video/mp4" => has_iso_bmff_ftyp(bytes),
        "video/quicktime" => {
            bytes.len() >= 8
                && matches!(
                    &bytes[4..8],
                    b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot"
                )
        }
        "audio/aac" => {
            bytes.starts_with(b"ID3")
                || bytes.starts_with(b"ADIF")
                || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xF6) == 0xF0)
                || (bytes.len() >= 2 && bytes[0] == 0x56 && (bytes[1] & 0xE0) == 0xE0)
        }
        "audio/ogg" | "audio/opus" => bytes.len() >= 4 && &bytes[0..4] == b"OggS",
        "audio/flac" => bytes.len() >= 4 && &bytes[0..4] == b"fLaC",
        "video/webm" | "video/x-matroska" => {
            bytes.len() >= 4 && bytes[0..4] == [0x1A, 0x45, 0xDF, 0xA3]
        }
        _ => false,
    };
    ensure!(valid, "附件类型与内容不符");
    Ok(mime)
}
pub fn validate_media_file(path: &Path, name: &Path) -> Result<&'static str> {
    let mut file =
        fs::File::open(path).with_context(|| format!("无法读取音视频 {}", name.display()))?;
    let mut header = [0u8; 64];
    let mut read_total = 0usize;
    while read_total < header.len() {
        let n = file
            .read(&mut header[read_total..])
            .with_context(|| format!("无法读取音视频 {}", name.display()))?;
        if n == 0 {
            break;
        }
        read_total += n;
    }
    validate_media_header(&header[..read_total], name)
}
pub fn validate_image(reader: impl BufRead + Seek, name: &Path) -> Result<()> {
    let reader = image::ImageReader::new(reader)
        .with_guessed_format()
        .with_context(|| format!("无法读取图片 {}", name.display()))?;
    reader
        .decode()
        .with_context(|| format!("无法解码图片 {}", name.display()))?;
    Ok(())
}
pub fn validate_image_file(path: &Path, name: &Path) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("无法读取图片 {}", name.display()))?;
    validate_image(BufReader::new(file), name)
}
pub(crate) fn read_attachment(p: &Path) -> Result<Vec<u8>> {
    ensure!(p.is_absolute() && p.is_file(), "附件不存在或不是文件");
    ensure!(fs::metadata(p)?.len() <= 8 * 1024 * 1024, "附件超过 8 MiB");
    fs::read(p).with_context(|| format!("无法读取附件 {}", p.display()))
}
pub fn content(p: &Path) -> Result<(String, String, usize)> {
    decode(p, read_attachment(p)?)
}
pub(crate) fn decode(p: &Path, bytes: Vec<u8>) -> Result<(String, String, usize)> {
    ensure!(bytes.len() <= 8 * 1024 * 1024, "附件超过 8 MiB");
    if let Some(mime) = image_mime(p) {
        validate_image(Cursor::new(&bytes), p)?;
        Ok((STANDARD.encode(bytes), mime.into(), 0))
    } else {
        let decoded = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
            ensure!((bytes.len() - 2).is_multiple_of(2), "UTF-16 附件末尾不完整");
            let units = bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    if bytes[0] == 0xff {
                        u16::from_le_bytes([pair[0], pair[1]])
                    } else {
                        u16::from_be_bytes([pair[0], pair[1]])
                    }
                })
                .collect::<Vec<_>>();
            String::from_utf16(&units)?
        } else {
            String::from_utf8(bytes)?
                .trim_start_matches('\u{feff}')
                .to_owned()
        };
        let text = decoded.replace("\r\n", "\n").replace('\r', "\n");
        let lines = text.split('\n').count();
        Ok((text, String::new(), lines))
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

fn encode_compact_image(thumb: &DynamicImage) -> Option<(&'static str, Vec<u8>)> {
    if thumb.color().has_alpha() {
        let mut png_out = Vec::new();
        if thumb
            .write_to(&mut Cursor::new(&mut png_out), ImageFormat::Png)
            .is_ok()
            && !png_out.is_empty()
            && png_out.len() <= MAX_THUMBNAIL_PNG_BYTES
        {
            return Some(("image/png", png_out));
        }
        let rgb = flatten_rgba_to_rgb(thumb);
        let jpg = encode_jpeg_thumbnail(&rgb)?;
        return Some(("image/jpeg", jpg));
    }
    let rgb = thumb.to_rgb8();
    let jpg = encode_jpeg_thumbnail(&rgb)?;
    Some(("image/jpeg", jpg))
}

fn encode_thumbnail(
    img: &DynamicImage,
    orientation: Orientation,
    max_dimension: u32,
) -> Option<(&'static str, Vec<u8>)> {
    if max_dimension == 0 {
        return None;
    }
    let (w, h) = (img.width(), img.height());
    if !thumbnail_dimensions_allowed(w, h) {
        return None;
    }
    let target = max_dimension.clamp(MIN_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION);
    let needs_resize = w > target || h > target;
    let needs_orient = orientation != Orientation::NoTransforms;
    if !needs_resize && !needs_orient {
        return None;
    }
    let mut thumb = if needs_resize {
        img.thumbnail(target, target)
    } else {
        img.clone()
    };
    if needs_orient {
        thumb.apply_orientation(orientation);
    }
    encode_compact_image(&thumb)
}

fn render_bounded_thumbnail<'a>(
    bytes: &'a [u8],
    max_dimension: u32,
    keep_small: bool,
) -> Option<(&'static str, &'static str, &'static str, Cow<'a, [u8]>)> {
    if max_dimension == 0 || bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_INPUT_BYTES {
        return None;
    }
    let (format, ext, mime) = sniff_image_format(bytes)?;

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(thumbnail_decode_limits());
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if !thumbnail_dimensions_allowed(w, h) {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let target = max_dimension.clamp(MIN_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION);
    let needs_transform = w > target || h > target || orientation != Orientation::NoTransforms;
    if !needs_transform && !keep_small {
        return None;
    }
    let decoded = DynamicImage::from_decoder(decoder).ok()?;
    let (thumb_mime, thumb_bytes) = if needs_transform {
        let (encoded_mime, encoded_bytes) = encode_thumbnail(&decoded, orientation, max_dimension)?;
        (encoded_mime, Cow::Owned(encoded_bytes))
    } else if bytes.len() <= MAX_THUMBNAIL_OUTPUT_BYTES {
        (mime, Cow::Borrowed(bytes))
    } else {
        let (encoded_mime, encoded_bytes) = encode_compact_image(&decoded)?;
        (encoded_mime, Cow::Owned(encoded_bytes))
    };
    Some((ext, mime, thumb_mime, thumb_bytes))
}

/// Generates a bounded thumbnail for png/jpeg/gif/bmp/webp inputs; returns `None` when
/// no resizing/orientation is needed or when decoding/limits fail so callers can safely fall back.
pub(crate) fn thumbnail_image(bytes: &[u8], max_dimension: u32) -> Option<(&'static str, Vec<u8>)> {
    let (_, _, thumb_mime, thumb_bytes) = render_bounded_thumbnail(bytes, max_dimension, false)?;
    Some((thumb_mime, thumb_bytes.into_owned()))
}

/// Sniffs image format and returns a compact thumbnail object `{name, mime, dataUrl}`.
pub(crate) fn image_thumbnail(bytes: &[u8], max_dimension: u32) -> Option<ImageThumbnail> {
    let effective_dim = if max_dimension == 0 {
        DEFAULT_THUMBNAIL_DIMENSION
    } else {
        max_dimension
    };
    let (ext, mime, thumb_mime, thumb_bytes) =
        render_bounded_thumbnail(bytes, effective_dim, true)?;
    Some(ImageThumbnail {
        name: format!("screenshot.{ext}"),
        mime: mime.to_owned(),
        data_url: format!(
            "data:{thumb_mime};base64,{}",
            STANDARD.encode(thumb_bytes.as_ref())
        ),
    })
}

fn parse_max_dimension(b: &Value) -> u32 {
    b.get("maxDimension")
        .and_then(Value::as_u64)
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

pub(crate) fn save_bytes(st: &State, bytes: &[u8], max_dimension: u32) -> Result<Value> {
    ensure!(bytes.len() <= 48 * 1024 * 1024, "剪贴板图片过大");
    let img = if let Ok(format) = image::guess_format(bytes) {
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        let mut limits = Limits::default();
        limits.max_alloc = Some(MAX_THUMBNAIL_DECODE_ALLOC_BYTES);
        reader.limits(limits);
        let mut decoder = reader.into_decoder()?;
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let mut decoded = DynamicImage::from_decoder(decoder)?;
        if orientation != Orientation::NoTransforms {
            decoded.apply_orientation(orientation);
        }
        decoded
    } else {
        let decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes))?;
        ensure!(
            decoder.total_bytes() <= MAX_THUMBNAIL_DECODE_ALLOC_BYTES,
            "位图过大"
        );
        DynamicImage::from_decoder(decoder)?
    };
    let mut png = Cursor::new(Vec::new());
    img.write_to(&mut png, ImageFormat::Png)?;
    let png = png.into_inner();
    ensure!(png.len() <= 8 * 1024 * 1024, "转换后的截图超过 8 MiB");
    let dir = st.dir.join("pasted-images");
    fs::create_dir_all(&dir)?;
    let name = format!("screenshot-{}.png", id());
    let path = dir.join(&name);
    fs::write(&path, &png)?;
    let data_url = if max_dimension > 0
        && let Some((thumb_mime, thumb_bytes)) =
            encode_thumbnail(&img, Orientation::NoTransforms, max_dimension)
    {
        format!("data:{thumb_mime};base64,{}", STANDARD.encode(thumb_bytes))
    } else {
        format!("data:image/png;base64,{}", STANDARD.encode(png))
    };
    Ok(json!({"found":true,"name":name,"path":path,"mime":"image/png","dataUrl":data_url}))
}
#[cfg(windows)]
fn clipboard() -> Result<Option<Vec<u8>>> {
    // Workaround for NSH upstream limitation: Clipboard.readImage() does not decode raw Windows
    // CF_DIBV5 (17) / CF_DIB (8) formats produced by screenshot tools such as Snipaste.
    // TODO(longbridge/nsh): remove once NSH Clipboard.readImage() decodes CF_DIBV5/CF_DIB natively.
    use windows_sys::Win32::System::{DataExchange::*, Memory::*};
    // SAFETY: The clipboard stays open and its global allocation stays locked through the copy.
    unsafe {
        ensure!(OpenClipboard(std::ptr::null_mut()) != 0, "剪贴板正被占用");
        let format = RegisterClipboardFormatW(windows_sys::w!("PNG"));
        let mut bytes = None;
        for fmt in [format, 17, 8] {
            let handle = GetClipboardData(fmt);
            if handle.is_null() {
                continue;
            }
            let size = GlobalSize(handle);
            if size == 0 || size > 48 * 1024 * 1024 {
                continue;
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                continue;
            }
            bytes = Some(std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec());
            GlobalUnlock(handle);
            break;
        }
        CloseClipboard();
        Ok(bytes)
    }
}
pub(crate) fn pack_binary_image(mime: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(mime.starts_with("image/"), "文件不是图片");
    let mime_bytes = mime.as_bytes();
    let len = u8::try_from(mime_bytes.len()).context("附件类型无效")?;
    let mut out = Vec::with_capacity(1 + mime_bytes.len() + bytes.len());
    out.push(len);
    out.extend_from_slice(mime_bytes);
    out.extend_from_slice(bytes);
    Ok(out)
}
pub(crate) fn pack_binary_media(mime: &str, bytes: &[u8]) -> Result<Vec<u8>> {
    ensure!(is_media_mime(mime), "文件不是音视频");
    let mime_bytes = mime.as_bytes();
    let len = u8::try_from(mime_bytes.len()).context("附件类型无效")?;
    let mut out = Vec::with_capacity(1 + mime_bytes.len() + bytes.len());
    out.push(len);
    out.extend_from_slice(mime_bytes);
    out.extend_from_slice(bytes);
    Ok(out)
}
#[allow(dead_code)]
pub(crate) fn unpack_binary_media(payload: &[u8]) -> Result<(&str, &[u8])> {
    let (&mime_len, rest) = payload.split_first().context("媒体载荷格式无效")?;
    let mime_len = usize::from(mime_len);
    ensure!(
        mime_len > 0 && rest.len() >= mime_len,
        "媒体载荷类型头无效"
    );
    let (mime_bytes, bytes) = rest.split_at(mime_len);
    let mime = std::str::from_utf8(mime_bytes).context("媒体类型编码无效")?;
    ensure!(is_media_mime(mime), "文件不是音视频");
    Ok((mime, bytes))
}

const MEDIA_PREVIEW_CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;
const MEDIA_PREVIEW_CACHE_MAX_FILES: usize = 32;

pub(crate) fn path_to_file_url(path: &Path) -> Result<String> {
    let resolved = canonicalize_local_path(path).or_else(|_| std::path::absolute(path))?;
    #[cfg(windows)]
    let normalized = {
        let raw = resolved.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\")
            && !stripped.starts_with(r"UNC\")
        {
            PathBuf::from(stripped)
        } else {
            resolved
        }
    };
    #[cfg(not(windows))]
    let normalized = resolved;
    url::Url::from_file_path(&normalized)
        .map(String::from)
        .map_err(|()| anyhow::anyhow!("无法构造媒体文件 URL"))
}

fn prune_media_preview_cache(cache_dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let keep_name = keep.file_name().map(std::ffi::OsStr::to_os_string);
    let mut keep_bytes = fs::metadata(keep).map_or(0, |meta| meta.len());
    let mut keep_seen = false;
    let mut candidates: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(".tmp") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if keep_name.as_ref().is_some_and(|k| k == &name) {
            keep_bytes = meta.len();
            keep_seen = true;
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        candidates.push((entry.path(), meta.len(), modified));
    }
    candidates.sort_by_key(|(_, _, modified)| *modified);
    let mut total_bytes = keep_bytes
        .saturating_add(candidates.iter().map(|(_, len, _)| *len).sum::<u64>());
    let mut total_files = usize::from(keep_seen).saturating_add(candidates.len());
    for (path, len, _) in candidates {
        if total_bytes <= MEDIA_PREVIEW_CACHE_MAX_BYTES
            && total_files <= MEDIA_PREVIEW_CACHE_MAX_FILES
        {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            total_files = total_files.saturating_sub(1);
        }
    }
}

fn is_directly_playable_media_path(st: &State, path: &Path) -> bool {
    if media_mime(path).is_none() {
        return false;
    }
    let Ok(real) = canonicalize_local_path(path) else {
        return false;
    };
    let media_root = st
        .nsh_data_dir()
        .unwrap_or_else(|| st.dir.clone())
        .join(crate::uploads::MEDIA_DIR);
    let cache_root = st.media_preview_cache_dir();
    for base in [media_root, cache_root] {
        if let Ok(canon_base) = canonicalize_local_path(&base)
            && canonical_path_within(&canon_base, &real)
        {
            return true;
        }
    }
    false
}

fn stage_media_preview_file(st: &State, src: &Path, ext: &str) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};

    let meta = fs::metadata(src).with_context(|| format!("无法读取音视频 {}", src.display()))?;
    ensure!(meta.is_file(), "目标不是普通文件");
    let len = meta.len();
    ensure!(
        len <= crate::uploads::MAX_MEDIA_FILE_BYTES as u64,
        "媒体附件超过 50 MiB"
    );
    let canonical_src = canonicalize_local_path(src).unwrap_or_else(|_| src.to_path_buf());
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0u128, |d| d.as_nanos());
    let mut hasher = Sha256::new();
    hasher.update(canonical_src.to_string_lossy().as_bytes());
    hasher.update(len.to_le_bytes());
    hasher.update(modified_nanos.to_le_bytes());
    let key = hex::encode(&hasher.finalize()[..16]);

    let cache_dir = st.media_preview_cache_dir();
    fs::create_dir_all(&cache_dir)?;
    let target = cache_dir.join(format!("{key}.{ext}"));
    if let Ok(existing) = fs::symlink_metadata(&target)
        && !existing.file_type().is_symlink()
        && existing.is_file()
        && existing.len() == len
    {
        return Ok(target);
    }

    if fs::hard_link(src, &target).is_err() {
        let mut src_file = fs::File::open(src)?;
        let mut temp = tempfile::NamedTempFile::new_in(&cache_dir)?;
        std::io::copy(&mut src_file, &mut temp)?;
        match temp.persist_noclobber(&target) {
            Ok(_) => {}
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.error.into()),
        }
    }
    prune_media_preview_cache(&cache_dir, &target);
    Ok(target)
}

/// Persists downloaded remote media bytes into `<cache_dir>/media-preview/` with LRU eviction
/// and returns both the cached path and its `file:///` playback URL.
#[allow(dead_code)]
pub(crate) fn cache_media_preview_bytes(
    st: &State,
    mime: &str,
    bytes: &[u8],
) -> Result<(PathBuf, String)> {
    use sha2::{Digest, Sha256};

    ensure!(is_media_mime(mime), "文件不是音视频");
    ensure!(
        !bytes.is_empty() && bytes.len() <= crate::uploads::MAX_MEDIA_FILE_BYTES,
        "媒体附件超过 50 MiB"
    );
    let ext = media_ext_for_mime(mime).context("不支持的音视频类型")?;
    let digest = Sha256::digest(bytes);
    let key = hex::encode(&digest[..16]);
    let cache_dir = st.media_preview_cache_dir();
    fs::create_dir_all(&cache_dir)?;
    let target = cache_dir.join(format!("{key}.{ext}"));
    let expected_len = u64::try_from(bytes.len())?;
    let already_cached = fs::symlink_metadata(&target)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file() && meta.len() == expected_len);
    if already_cached {
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&target) {
            let _ = file.set_modified(SystemTime::now());
        }
    } else {
        let mut temp = tempfile::NamedTempFile::new_in(&cache_dir)?;
        temp.write_all(bytes)?;
        match temp.persist_noclobber(&target) {
            Ok(_) => {}
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.error.into()),
        }
    }
    prune_media_preview_cache(&cache_dir, &target);
    let url = path_to_file_url(&target)?;
    Ok((target, url))
}

pub(crate) fn media_file_response(
    st: &State,
    file_path: &Path,
    name: &str,
    mime: &str,
    b: &Value,
    binary: bool,
) -> Result<crate::remote_storage::Response> {
    ensure!(is_media_mime(mime), "文件不是音视频");
    let meta = fs::metadata(file_path)
        .with_context(|| format!("无法读取音视频 {}", file_path.display()))?;
    ensure!(meta.is_file(), "目标不是普通文件");
    ensure!(
        meta.len() <= crate::uploads::MAX_MEDIA_FILE_BYTES as u64,
        "媒体附件超过 50 MiB"
    );
    if binary && b["binary"] == true {
        let bytes = fs::read(file_path)?;
        ensure!(
            bytes.len() <= crate::uploads::MAX_MEDIA_FILE_BYTES,
            "媒体附件超过 50 MiB"
        );
        return Ok(crate::remote_storage::Response::Binary(pack_binary_media(
            mime, &bytes,
        )?));
    }
    let ext = canonical_media_ext(Path::new(name), mime);
    let playable = if is_directly_playable_media_path(st, file_path) {
        file_path.to_path_buf()
    } else {
        stage_media_preview_file(st, file_path, ext)?
    };
    let url = path_to_file_url(&playable)?;
    Ok(crate::remote_storage::Response::Json(json!({
        "mime": mime,
        "name": name,
        "bytes": i64::try_from(meta.len())?,
        "url": url,
    })))
}

/// Serves a local audio/video file as a playable `file:///` JSON response or binary payload.
pub(crate) fn media_local_file(
    st: &State,
    p: &Path,
    b: &Value,
    binary: bool,
) -> Result<crate::remote_storage::Response> {
    ensure!(!path_has_git_dir_component(p), "禁止访问 .git 内部文件");
    let mime = validate_media_file(p, p)?;
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("media");
    media_file_response(st, p, name, mime, b, binary)
}

/// Resolves a `repo-file:<id>` or local desktop media path for `/attachments/media`.
pub(crate) fn media_response(
    st: &State,
    b: &Value,
    binary: bool,
) -> Result<crate::remote_storage::Response> {
    let path = field(b, "path")?;
    if let Some(id) = path.strip_prefix(crate::uploads::REPO_FILE_PREFIX) {
        let (name, mime, content): (String, String, String) = st.read_snapshot(|db| {
            if let Some(row) = db
                .query_row(
                    "SELECT name,mime,content FROM message_files WHERE id=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
            {
                return Ok(row);
            }
            db.query_row(
                "SELECT name,mime,content FROM native_queued_files WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .context("媒体附件不存在")
        })?;
        ensure!(is_media_mime(&mime), "文件不是音视频");
        let disk_path = crate::uploads::disk_blob_path(st, &content)?;
        return media_file_response(st, &disk_path, &name, &mime, b, binary);
    }
    let root = optional_non_empty_str(b, "root")?;
    let requirement = optional_non_empty_str(b, "requirement")?;
    let resolved = resolve_local_path(st, path, root, requirement)?;
    media_local_file(st, &resolved, b, binary)
}
pub(crate) fn image_response(
    mime: &str,
    bytes: &[u8],
    body: &Value,
    binary: bool,
) -> Result<crate::remote_storage::Response> {
    let thumbnail = thumbnail_image(bytes, parse_max_dimension(body));
    let (mime, bytes) = thumbnail
        .as_ref()
        .map_or((mime, bytes), |(mime, bytes)| (*mime, bytes.as_slice()));
    if binary && body["binary"] == true {
        return Ok(crate::remote_storage::Response::Binary(pack_binary_image(
            mime, bytes,
        )?));
    }
    Ok(crate::remote_storage::Response::Json(json!({
        "mime": mime, "dataUrl": format!("data:{mime};base64,{}", STANDARD.encode(bytes))
    })))
}
fn preview_stored_image(
    data: &str,
    mime: &str,
    b: &Value,
    binary: bool,
    want_binary: bool,
    max_dimension: u32,
) -> Result<crate::remote_storage::Response> {
    ensure!(mime.starts_with("image/"), "文件不是图片");
    if max_dimension == 0 && !want_binary {
        return Ok(crate::remote_storage::Response::Json(
            json!({"mime": mime, "dataUrl": format!("data:{mime};base64,{data}")}),
        ));
    }
    image_response(mime, &STANDARD.decode(data)?, b, binary)
}

/// Parsed form of a user- or agent-supplied local path or `file://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedLocalPath {
    Absolute(PathBuf),
    Relative(PathBuf),
}

/// Safe desktop dispatch mode for `/open-local-path`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalOpenAction {
    Open,
    Reveal,
}

impl LocalOpenAction {
    pub(crate) const fn mode_str(self) -> &'static str {
        match self {
            Self::Open => "opened",
            Self::Reveal => "revealed",
        }
    }
}

/// Passive document, image, and media suffixes safe to hand directly to the OS default viewer.
const PASSIVE_LOCAL_OPEN_EXTENSIONS: &[&str] = &[
    "md", "markdown", "txt", "log", "pdf", "csv", "json", "yaml", "yml", "toml", "xml", "svg",
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "mp3", "wav", "m4a", "aac", "ogg", "opus", "flac",
    "mp4", "m4v", "webm", "mov", "mkv",
];

/// Directory bundle extensions (such as macOS `.app`) that execute when opened directly.
const EXECUTABLE_BUNDLE_EXTENSIONS: &[&str] = &[
    "app", "action", "workflow", "prefpane", "kext", "mpkg", "pkg",
];

pub(crate) fn optional_non_empty_str<'a>(b: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match b.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then_some(trimmed))
        }
        Some(_) => bail!("字段 {key} 无效"),
    }
}

pub(crate) fn canonicalize_local_path(path: &Path) -> std::io::Result<PathBuf> {
    nsh_core::access::canonicalize(path)
}

pub(crate) fn canonical_paths_equal(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut a_it = a.components();
        let mut b_it = b.components();
        loop {
            match (a_it.next(), b_it.next()) {
                (None, None) => return true,
                (Some(ca), Some(cb)) => {
                    if !ca.as_os_str().eq_ignore_ascii_case(cb.as_os_str()) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub(crate) fn canonical_path_within(base: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut base_it = base.components();
        let mut target_it = target.components();
        loop {
            match (base_it.next(), target_it.next()) {
                (None, _) => return true,
                (Some(_), None) => return false,
                (Some(a), Some(b)) => {
                    if !a.as_os_str().eq_ignore_ascii_case(b.as_os_str()) {
                        return false;
                    }
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        target.starts_with(base)
    }
}

pub(crate) fn path_has_git_dir_component(path: &Path) -> bool {
    path.components()
        .any(|part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")))
}

fn is_git_internal_relative(base: &Path, target: &Path) -> bool {
    let mut base_it = base.components();
    let mut target_it = target.components();
    for b_comp in &mut base_it {
        let Some(t_comp) = target_it.next() else {
            return false;
        };
        #[cfg(windows)]
        let matched = b_comp.as_os_str().eq_ignore_ascii_case(t_comp.as_os_str());
        #[cfg(not(windows))]
        let matched = b_comp == t_comp;
        if !matched {
            return false;
        }
    }
    target_it.any(|part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn percent_decode_utf8(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            let decoded = (hi << 4) | lo;
            ensure!(decoded != 0, "路径包含非法空字节");
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let text = String::from_utf8(out).context("路径百分号编码不是有效的 UTF-8")?;
    ensure!(!text.chars().any(char::is_control), "路径包含非法控制字符");
    Ok(text)
}

/// URI schemes always treated as protocols (never as root-level `file:line` relative paths).
const BLOCKED_URI_SCHEMES: &[&str] = &[
    "javascript",
    "vbscript",
    "jscript",
    "livescript",
    "mocha",
    "data",
    "blob",
    "about",
    "chrome",
    "ms-msdt",
    "cmd",
    "shell",
    "http",
    "https",
    "mailto",
    "tel",
    "sms",
    "urn",
    "geo",
    "sip",
    "sips",
    "ftp",
    "ftps",
    "ssh",
    "git",
    "ws",
    "wss",
    "repo-file",
    "board-file",
];

#[derive(Clone, Copy)]
struct LocalPathParseOptions {
    decode_percent: bool,
    strip_query_fragment: bool,
}

fn is_forbidden_unc_or_device_path(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'/' | b'\\') && matches!(b[1], b'/' | b'\\') {
        return true;
    }
    if b.len() >= 3 && b[0] == b'/' && b[1] == b'\\' && matches!(b[2], b'\\' | b'/') {
        return true;
    }
    #[cfg(windows)]
    {
        if let Some(Component::Prefix(prefix)) = Path::new(s).components().next()
            && !matches!(prefix.kind(), std::path::Prefix::Disk(_))
        {
            return true;
        }
    }
    false
}

fn starts_with_file_scheme(s: &str) -> bool {
    s.as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file:"))
}

fn has_other_url_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some(colon) = bytes.iter().position(|&b| b == b':') else {
        return false;
    };
    if colon < 2 {
        return false;
    }
    let valid_scheme = bytes[0].is_ascii_alphabetic()
        && bytes[1..colon]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid_scheme {
        return false;
    }
    if s[colon..].starts_with("://") {
        return true;
    }
    let scheme = &s[..colon];
    if BLOCKED_URI_SCHEMES
        .iter()
        .any(|blocked| scheme.eq_ignore_ascii_case(blocked))
    {
        return true;
    }
    let candidate = strip_query_and_fragment(s);
    if let Some(stripped) = strip_line_col_suffix(candidate)
        && stripped.len() == colon
    {
        return false;
    }
    true
}

pub(crate) fn is_windows_drive_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

fn is_windows_drive_relative(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && !matches!(b[2], b'/' | b'\\')
}

fn normalize_windows_drive_path(s: &str, allow_pipe: bool) -> Cow<'_, str> {
    let b = s.as_bytes();
    if b.len() >= 3
        && b[0] == b'/'
        && b[1].is_ascii_alphabetic()
        && (b[2] == b':' || (allow_pipe && b[2] == b'|'))
        && (b.len() == 3 || matches!(b[3], b'/' | b'\\'))
    {
        let drive = char::from(b[1]);
        let rest = &s[3..];
        if rest.is_empty() {
            return Cow::Owned(format!("{drive}:/"));
        }
        return Cow::Owned(format!("{drive}:{rest}"));
    }
    if b.len() == 2 && b[0].is_ascii_alphabetic() && (b[1] == b':' || (allow_pipe && b[1] == b'|'))
    {
        let drive = char::from(b[0]);
        return Cow::Owned(format!("{drive}:/"));
    }
    Cow::Borrowed(s)
}

pub(crate) fn strip_query_and_fragment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut cut = s.len();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'?' {
            cut = i;
            break;
        }
        if b == b'#' {
            let next = bytes.get(i + 1).copied();
            if !matches!(next, Some(b'/' | b'\\')) {
                cut = i;
                break;
            }
        }
    }
    &s[..cut]
}

fn strip_line_col_suffix(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let last_colon = bytes.iter().rposition(|&b| b == b':')?;
    let suffix = &s[last_colon + 1..];
    if suffix.is_empty() {
        return None;
    }
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let cut = if let Some((start, end)) = suffix.split_once('-') {
        let end_digits = end.strip_prefix(['L', 'l']).unwrap_or(end);
        if !is_digits(start) || !is_digits(end_digits) {
            return None;
        }
        last_colon
    } else if is_digits(suffix) {
        let before = &s[..last_colon];
        if let Some(prev_colon) = before.as_bytes().iter().rposition(|&b| b == b':')
            && prev_colon > 1
            && is_digits(&before[prev_colon + 1..])
        {
            prev_colon
        } else {
            last_colon
        }
    } else {
        return None;
    };
    if cut <= 1 || (cut == 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic()) {
        return None;
    }
    Some(&s[..cut])
}

fn parse_file_url(raw: &str) -> Result<PathBuf> {
    ensure!(
        raw.as_bytes()
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file:/")),
        "file:// URL 无效"
    );
    let url = url::Url::parse(raw).context("file:// URL 无效")?;
    ensure!(url.scheme() == "file", "file:// URL 无效");
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.port().is_none(),
        "不支持带认证或端口的 file:// URL"
    );
    if let Some(host) = url.host_str() {
        ensure!(
            host.is_empty() || host.eq_ignore_ascii_case("localhost"),
            "仅支持本机 file:// 路径"
        );
    }
    let decoded = percent_decode_utf8(url.path())?;
    ensure!(
        !is_forbidden_unc_or_device_path(&decoded),
        "不支持网络共享或设备路径"
    );
    let normalized = normalize_windows_drive_path(&decoded, true);
    ensure!(!normalized.is_empty(), "file:// URL 路径为空");
    ensure!(
        !is_forbidden_unc_or_device_path(normalized.as_ref()),
        "不支持网络共享或设备路径"
    );
    Ok(PathBuf::from(normalized.into_owned()))
}

fn parse_relative_path(raw: &str) -> Result<PathBuf> {
    let slash = raw.replace('\\', "/");
    let mut out = PathBuf::new();
    for comp in Path::new(&slash).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                ensure!(!seg.is_empty(), "路径无效");
                ensure!(
                    !seg.eq_ignore_ascii_case(".git"),
                    "禁止访问 .git 内部文件: {raw}"
                );
                out.push(seg);
            }
            Component::ParentDir => bail!("路径不允许包含上级目录跳转: {raw}"),
            Component::RootDir | Component::Prefix(_) => bail!("无效的相对路径: {raw}"),
        }
    }
    if out.as_os_str().is_empty() {
        Ok(PathBuf::from("."))
    } else {
        Ok(out)
    }
}

fn parse_local_path_with_options(raw: &str, opts: LocalPathParseOptions) -> Result<ParsedLocalPath> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty() && !trimmed.chars().any(char::is_control),
        "路径无效"
    );
    if starts_with_file_scheme(trimmed) {
        return Ok(ParsedLocalPath::Absolute(parse_file_url(trimmed)?));
    }
    ensure!(
        !is_forbidden_unc_or_device_path(trimmed),
        "不支持网络共享或设备路径"
    );
    ensure!(!has_other_url_scheme(trimmed), "不支持的路径协议");
    let stripped = if opts.strip_query_fragment {
        strip_query_and_fragment(trimmed)
    } else {
        trimmed
    };
    ensure!(!stripped.is_empty(), "路径无效");
    let text = if opts.decode_percent {
        Cow::Owned(percent_decode_utf8(stripped)?)
    } else {
        Cow::Borrowed(stripped)
    };
    ensure!(
        !is_forbidden_unc_or_device_path(text.as_ref()),
        "不支持网络共享或设备路径"
    );
    let normalized = normalize_windows_drive_path(text.as_ref(), false);
    ensure!(
        !is_forbidden_unc_or_device_path(normalized.as_ref()),
        "不支持网络共享或设备路径"
    );
    ensure!(
        !is_windows_drive_relative(normalized.as_ref()),
        "不支持相对盘符路径"
    );
    if is_windows_drive_absolute(normalized.as_ref())
        || normalized.starts_with('/')
        || Path::new(normalized.as_ref()).is_absolute()
    {
        return Ok(ParsedLocalPath::Absolute(PathBuf::from(
            normalized.into_owned(),
        )));
    }
    Ok(ParsedLocalPath::Relative(parse_relative_path(
        normalized.as_ref(),
    )?))
}

/// Parses a `file://` URL, absolute local path, or safe relative path.
pub(crate) fn parse_local_path(raw: &str) -> Result<ParsedLocalPath> {
    parse_local_path_with_options(
        raw,
        LocalPathParseOptions {
            decode_percent: true,
            strip_query_fragment: true,
        },
    )
}

/// Parses a bare local path without stripping `#`/`?` or percent-decoding (for literal filenames
/// containing `#` or `?` such as decoded `file#1.png`).
pub(crate) fn parse_local_path_literal(raw: &str) -> Result<ParsedLocalPath> {
    parse_local_path_with_options(
        raw,
        LocalPathParseOptions {
            decode_percent: false,
            strip_query_fragment: false,
        },
    )
}

fn managed_worktree_parents(st: &State, canon_root: &Path) -> Vec<PathBuf> {
    let mut parents = Vec::with_capacity(2);
    if let (Some(parent), Some(name)) = (canon_root.parent(), canon_root.file_name()) {
        let wt_root = parent.join(".worktrees").join(name);
        parents.push(canonicalize_local_path(&wt_root).unwrap_or(wt_root));
    }
    let canon_state = canonicalize_local_path(&st.dir).unwrap_or_else(|_| st.dir.clone());
    let legacy_root = canon_state.join("worktrees");
    parents.push(canonicalize_local_path(&legacy_root).unwrap_or(legacy_root));
    parents
}

fn is_managed_session_worktree(
    managed_parents: &[PathBuf],
    canon_root: &Path,
    canon_dir: &Path,
) -> bool {
    if canonical_paths_equal(canon_dir, canon_root) || canon_dir.file_name().is_none() {
        return false;
    }
    let Some(parent) = canon_dir.parent() else {
        return false;
    };
    managed_parents
        .iter()
        .any(|allowed| canonical_paths_equal(parent, allowed))
}

/// Returns canonicalized search roots in priority order: session candidate/managed worktrees first,
/// falling back to the repository root.
pub(crate) fn session_search_roots(
    db: &Connection,
    st: &State,
    root: &str,
    requirement: Option<&str>,
) -> Result<Vec<PathBuf>> {
    let root_trimmed = root.trim();
    ensure!(!root_trimmed.is_empty(), "缺少仓库根目录");
    let canon_root = canonicalize_local_path(Path::new(root_trimmed))
        .with_context(|| format!("无法访问仓库根目录 {root_trimmed}"))?;
    ensure!(canon_root.is_dir(), "仓库根目录不是目录");

    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !roots
            .iter()
            .any(|existing| canonical_paths_equal(existing, &dir))
        {
            roots.push(dir);
        }
    };

    if let Some(req) = requirement.map(str::trim).filter(|s| !s.is_empty())
        && let Some((sess_root, sess_dir)) = db
            .query_row(
                "SELECT root, dir FROM sessions WHERE id = ?",
                [req],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
    {
        let root_matches = sess_root == root_trimmed
            || canonicalize_local_path(Path::new(&sess_root))
                .ok()
                .is_some_and(|p| canonical_paths_equal(&p, &canon_root));
        if root_matches {
            let managed_parents = managed_worktree_parents(st, &canon_root);
            let mut candidates = Vec::new();
            if let Some(dir) = sess_dir {
                candidates.push(dir);
            }
            let mut wt_stmt = db.prepare_cached(
                "SELECT dir FROM worktrees
                 WHERE requirement = ?
                 ORDER BY CASE WHEN task IS NULL THEN 0 ELSE 1 END, rowid DESC",
            )?;
            for dir in wt_stmt.query_map([req], |r| r.get::<_, String>(0))? {
                candidates.push(dir?);
            }
            let mut task_stmt = db.prepare_cached(
                "SELECT dir FROM tasks
                 WHERE requirement = ? AND dir IS NOT NULL
                 ORDER BY ordinal DESC, created_at DESC",
            )?;
            for dir in task_stmt.query_map([req], |r| r.get::<_, String>(0))? {
                candidates.push(dir?);
            }
            for raw_dir in candidates {
                let trimmed = raw_dir.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let dir_path = Path::new(trimmed);
                if !dir_path.is_absolute() || !dir_path.is_dir() {
                    continue;
                }
                let Ok(canon_dir) = canonicalize_local_path(dir_path) else {
                    continue;
                };
                if canon_dir.is_dir()
                    && is_managed_session_worktree(&managed_parents, &canon_root, &canon_dir)
                {
                    push_unique(canon_dir);
                }
            }
        }
    }

    push_unique(canon_root);
    Ok(roots)
}

fn is_recoverable_path_lookup_io_error(io_err: &std::io::Error) -> bool {
    if matches!(
        io_err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename
    ) {
        return true;
    }
    #[cfg(windows)]
    if matches!(io_err.raw_os_error(), Some(123 | 161)) {
        return true;
    }
    false
}

fn is_recoverable_path_lookup_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(is_recoverable_path_lookup_io_error)
    })
}

fn resolve_parsed_local_path(
    parsed: &ParsedLocalPath,
    raw: &str,
    search_roots: Option<&[PathBuf]>,
) -> Result<PathBuf> {
    match parsed {
        ParsedLocalPath::Absolute(abs) => {
            ensure!(abs.is_absolute(), "路径不是当前系统的绝对路径: {raw}");
            canonicalize_local_path(abs).with_context(|| format!("无法访问路径 {raw}"))
        }
        ParsedLocalPath::Relative(rel) => {
            let roots = search_roots.context("解析相对路径需要提供仓库根目录")?;
            for base in roots {
                let candidate = base.join(rel);
                match canonicalize_local_path(&candidate) {
                    Ok(target) => {
                        ensure!(
                            canonical_path_within(base, &target),
                            "路径位于仓库外: {raw}"
                        );
                        ensure!(
                            !is_git_internal_relative(base, &target),
                            "禁止访问 .git 内部文件: {raw}"
                        );
                        return Ok(target);
                    }
                    Err(err) if is_recoverable_path_lookup_io_error(&err) => continue,
                    Err(err) => {
                        return Err(err).with_context(|| format!("无法访问路径 {raw}"));
                    }
                }
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("路径不存在: {raw}"),
            ))
            .with_context(|| format!("无法访问路径 {raw}"))
        }
    }
}

fn strip_parsed_line_col(parsed: &ParsedLocalPath) -> Option<ParsedLocalPath> {
    match parsed {
        ParsedLocalPath::Absolute(path) => {
            let stripped = strip_line_col_suffix(path.to_str()?)?;
            Some(ParsedLocalPath::Absolute(PathBuf::from(stripped)))
        }
        ParsedLocalPath::Relative(path) => {
            let stripped = strip_line_col_suffix(path.to_str()?)?;
            parse_relative_path(stripped)
                .ok()
                .map(ParsedLocalPath::Relative)
        }
    }
}

fn resolve_with_fallbacks(
    raw: &str,
    primary: &ParsedLocalPath,
    roots: Option<&[PathBuf]>,
) -> Result<PathBuf> {
    let primary_err = match resolve_parsed_local_path(primary, raw, roots) {
        Ok(resolved) => return Ok(resolved),
        Err(err) if is_recoverable_path_lookup_error(&err) => err,
        Err(err) => return Err(err),
    };

    let mut fallbacks = Vec::new();
    let mut push_fallback = |cand: ParsedLocalPath| {
        if &cand != primary && !fallbacks.contains(&cand) {
            fallbacks.push(cand);
        }
    };

    if !starts_with_file_scheme(raw.trim()) {
        if let Ok(unstripped_literal) = parse_local_path_literal(raw) {
            let without_line = strip_parsed_line_col(&unstripped_literal);
            push_fallback(unstripped_literal);
            if let Some(stripped_line) = without_line {
                push_fallback(stripped_line);
            }
        }
        if let Ok(unstripped_decoded) = parse_local_path_with_options(
            raw,
            LocalPathParseOptions {
                decode_percent: true,
                strip_query_fragment: false,
            },
        ) {
            push_fallback(unstripped_decoded);
        }
        if let Ok(stripped_literal) = parse_local_path_with_options(
            raw,
            LocalPathParseOptions {
                decode_percent: false,
                strip_query_fragment: true,
            },
        ) {
            push_fallback(stripped_literal);
        }
    }

    if let Some(without_line) = strip_parsed_line_col(primary) {
        push_fallback(without_line);
    }

    for candidate in fallbacks {
        match resolve_parsed_local_path(&candidate, raw, roots) {
            Ok(resolved) => return Ok(resolved),
            Err(err) if is_recoverable_path_lookup_error(&err) => continue,
            Err(err) => return Err(err),
        }
    }

    Err(primary_err)
}

/// Resolves a `file://` URL, absolute local path, or repository/worktree-relative path
/// to an existing canonicalized local path using an existing DB connection.
pub(crate) fn resolve_local_path_in_db(
    db: &Connection,
    st: &State,
    raw: &str,
    root: Option<&str>,
    requirement: Option<&str>,
) -> Result<PathBuf> {
    let primary = parse_local_path(raw)?;
    let roots = if matches!(primary, ParsedLocalPath::Relative(_)) {
        let root_str = root.context("解析相对路径需要提供仓库根目录")?;
        Some(session_search_roots(db, st, root_str, requirement)?)
    } else {
        None
    };
    resolve_with_fallbacks(raw, &primary, roots.as_deref())
}

/// Resolves a `file://` URL, absolute local path, or repository/worktree-relative path
/// to an existing canonicalized local path.
pub(crate) fn resolve_local_path(
    st: &State,
    raw: &str,
    root: Option<&str>,
    requirement: Option<&str>,
) -> Result<PathBuf> {
    let primary = parse_local_path(raw)?;
    if matches!(primary, ParsedLocalPath::Relative(_)) {
        return st.read_snapshot(|db| resolve_local_path_in_db(db, st, raw, root, requirement));
    }
    resolve_with_fallbacks(raw, &primary, None)
}

/// Pure safety classifier determining whether a target should be opened directly or revealed in
/// the file manager.
pub(crate) fn classify_local_open_target(path: &Path, is_dir: bool) -> LocalOpenAction {
    let ext = path.extension().and_then(|e| e.to_str());
    if is_dir {
        if ext.is_some_and(|e| {
            EXECUTABLE_BUNDLE_EXTENSIONS
                .iter()
                .any(|bundle| e.eq_ignore_ascii_case(bundle))
        }) {
            return LocalOpenAction::Reveal;
        }
        return LocalOpenAction::Open;
    }
    if ext.is_some_and(|e| {
        PASSIVE_LOCAL_OPEN_EXTENSIONS
            .iter()
            .any(|allowed| e.eq_ignore_ascii_case(allowed))
    }) {
        LocalOpenAction::Open
    } else {
        LocalOpenAction::Reveal
    }
}

/// Validates an existing canonicalized local path and classifies its safe desktop open action.
pub(crate) fn classify_local_open_path(path: &Path) -> Result<LocalOpenAction> {
    ensure!(!path_has_git_dir_component(path), "禁止访问 .git 内部文件");
    let meta = fs::metadata(path).with_context(|| format!("无法访问路径 {}", path.display()))?;
    ensure!(
        meta.is_dir() || meta.is_file(),
        "目标不是有效的文件或目录: {}",
        path.display()
    );
    Ok(classify_local_open_target(path, meta.is_dir()))
}

/// Renders a JSON or binary preview for an already-resolved canonical local image path.
pub(crate) fn preview_local_file(
    p: &Path,
    b: &Value,
    binary: bool,
) -> Result<crate::remote_storage::Response> {
    ensure!(!path_has_git_dir_component(p), "禁止访问 .git 内部文件");
    let want_binary = binary && b["binary"] == true;
    let max_dimension = parse_max_dimension(b);
    let mime = image_mime(p).context("文件不是图片")?;
    let bytes = read_attachment(p)?;
    if max_dimension > 0
        && let Some((thumb_mime, thumb_bytes)) = thumbnail_image(&bytes, max_dimension)
    {
        if want_binary {
            return Ok(crate::remote_storage::Response::Binary(pack_binary_image(
                thumb_mime,
                &thumb_bytes,
            )?));
        }
        return Ok(crate::remote_storage::Response::Json(json!({
            "mime": thumb_mime,
            "dataUrl": format!("data:{thumb_mime};base64,{}", STANDARD.encode(thumb_bytes)),
        })));
    }
    validate_image(Cursor::new(&bytes), p)?;
    if want_binary {
        return Ok(crate::remote_storage::Response::Binary(pack_binary_image(
            mime, &bytes,
        )?));
    }
    Ok(crate::remote_storage::Response::Json(json!({
        "mime": mime,
        "dataUrl": format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
    })))
}

pub(crate) fn preview_response(
    st: &State,
    b: &Value,
    binary: bool,
) -> Result<crate::remote_storage::Response> {
    let path = field(b, "path")?;
    let want_binary = binary && b["binary"] == true;
    let max_dimension = parse_max_dimension(b);
    if let Some(id) = path.strip_prefix(crate::uploads::REPO_FILE_PREFIX) {
        let (data, mime) = st.read_snapshot(|db| {
            Ok(db.query_row(
                "SELECT content,mime FROM message_files WHERE id=?",
                [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )?)
        })?;
        return preview_stored_image(&data, &mime, b, binary, want_binary, max_dimension);
    }
    if let Some(id) = path.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX) {
        ensure!(!id.is_empty(), "公告板附件标识无效");
        let file = st
            .read_snapshot(|db| crate::repo::board::attachments::load_file(db, id))?
            .context("公告板附件不存在")?;
        return preview_stored_image(
            &file.content,
            &file.mime,
            b,
            binary,
            want_binary,
            max_dimension,
        );
    }
    let root = optional_non_empty_str(b, "root")?;
    let requirement = optional_non_empty_str(b, "requirement")?;
    let resolved = resolve_local_path(st, path, root, requirement)?;
    preview_local_file(&resolved, b, binary)
}
fn check_local_attachment(path: &Path) -> (bool, Option<&'static str>) {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return (false, Some("路径无效"));
    }
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (false, Some("文件不存在"));
        }
        Err(_) => return (false, Some("文件不可读")),
    };
    if !meta.is_file() {
        return (false, Some("不是普通文件"));
    }
    match fs::File::open(path) {
        Ok(_) => (true, None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (false, Some("文件不存在")),
        Err(_) => (false, Some("文件不可读")),
    }
}

pub(crate) fn check_attachments(st: &State, b: &Value) -> Result<Value> {
    let paths = b
        .get("paths")
        .and_then(Value::as_array)
        .context("缺少附件路径列表")?;
    let root = b
        .get("root")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let requirement = b
        .get("requirement")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut parsed_paths = Vec::with_capacity(paths.len());
    let mut repo_ids = Vec::new();
    let mut board_ids = Vec::new();
    for item in paths {
        let raw = item.as_str().context("附件路径无效")?;
        if let Some(fid) = raw.strip_prefix(crate::uploads::REPO_FILE_PREFIX)
            && !fid.is_empty()
        {
            repo_ids.push(fid);
        } else if let Some(fid) = raw.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX)
            && !fid.is_empty()
        {
            board_ids.push(fid);
        }
        parsed_paths.push(raw);
    }
    let (existing_repo_ids, existing_board_ids): (
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    ) = if repo_ids.is_empty() && board_ids.is_empty() {
        (
            std::collections::HashSet::new(),
            std::collections::HashSet::new(),
        )
    } else {
        st.read_snapshot(|db| {
            let mut found_repo = std::collections::HashSet::with_capacity(repo_ids.len());
            if !repo_ids.is_empty() {
                let mut stmt = db.prepare(
                    "SELECT f.content FROM message_files f
                     JOIN messages m ON m.id = f.message
                     JOIN sessions s ON s.id = m.requirement
                     WHERE f.id = ?
                       AND (? IS NULL OR s.root = ?)
                       AND (? IS NULL OR m.requirement = ?)",
                )?;
                for fid in repo_ids {
                    match stmt.query_row(
                        rusqlite::params![fid, root, root, requirement, requirement],
                        |r| r.get::<_, String>(0),
                    ) {
                        Ok(content) => {
                            let ok = if crate::uploads::parse_disk_blob_name(&content).is_some() {
                                crate::uploads::disk_blob_path(st, &content).is_ok()
                            } else {
                                true
                            };
                            if ok {
                                found_repo.insert(fid.to_owned());
                            }
                        }
                        Err(rusqlite::Error::QueryReturnedNoRows) => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
            let mut found_board = std::collections::HashSet::with_capacity(board_ids.len());
            for fid in board_ids {
                if crate::repo::board::attachments::file_exists_in_scope(
                    db,
                    fid,
                    root,
                    requirement,
                )? {
                    found_board.insert(fid.to_owned());
                }
            }
            Ok((found_repo, found_board))
        })?
    };
    let results: Vec<Value> = parsed_paths
        .into_iter()
        .map(|raw| {
            let (available, reason) =
                if let Some(fid) = raw.strip_prefix(crate::uploads::REPO_FILE_PREFIX) {
                    if !fid.is_empty() && existing_repo_ids.contains(fid) {
                        (true, None)
                    } else {
                        (false, Some("仓库附件不存在"))
                    }
                } else if let Some(fid) = raw.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX) {
                    if !fid.is_empty() && existing_board_ids.contains(fid) {
                        (true, None)
                    } else {
                        (false, Some("公告板附件不存在"))
                    }
                } else {
                    check_local_attachment(Path::new(raw))
                };
            let mut entry = json!({
                "path": raw,
                "available": available,
            });
            if let Some(reason) = reason {
                entry["reason"] = json!(reason);
            }
            entry
        })
        .collect();
    Ok(json!({ "results": results }))
}

pub fn attachment(st: &State, route: &str, b: &Value) -> Result<Value> {
    match route {
        "/attachments/paste" => {
            let s = field(b, "data")?;
            ensure!(s.len() <= 64 * 1024 * 1024, "剪贴板图片过大");
            let max_dimension = parse_max_dimension(b);
            save_bytes(st, &STANDARD.decode(s)?, max_dimension)
        }
        "/attachments/paste-clipboard" => {
            #[cfg(windows)]
            if let Some(bytes) = clipboard()? {
                return save_bytes(st, &bytes, parse_max_dimension(b));
            }
            Ok(json!({"found":false}))
        }
        "/attachments/check" => check_attachments(st, b),
        "/attachments/preview" => match preview_response(st, b, false)? {
            crate::remote_storage::Response::Json(value) => Ok(value),
            crate::remote_storage::Response::Binary(_) => {
                unreachable!("local image preview returns JSON")
            }
        },
        "/attachments/media" => match media_response(st, b, false)? {
            crate::remote_storage::Response::Json(value) => Ok(value),
            crate::remote_storage::Response::Binary(_) => {
                unreachable!("local media response returns JSON")
            }
        },
        _ => anyhow::bail!("未知附件操作 {route}"),
    }
}

fn impeccable_workflows(markdown: &str) -> Vec<Value> {
    let mut lines = markdown.lines().map(str::trim);
    if !lines.any(|line| line == "## Commands") {
        return Vec::new();
    }
    let mut rows = lines.skip_while(|line| line.is_empty());
    let Some(header) = rows.next() else {
        return Vec::new();
    };
    let columns: Vec<_> = header.trim_matches('|').split('|').map(str::trim).collect();
    let (Some(command), Some(description)) = (
        columns.iter().position(|&col| col == "Command"),
        columns.iter().position(|&col| col == "Description"),
    ) else {
        return Vec::new();
    };
    rows.skip(1)
        .take_while(|line| line.contains('|') && !line.starts_with('#'))
        .filter_map(|row| {
            let cells: Vec<_> = row.trim_matches('|').split('|').map(str::trim).collect();
            let name = cells
                .get(command)?
                .trim_matches('`')
                .split_whitespace()
                .next()?;
            if !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return None;
            }
            let source = *cells.get(description)?;
            let summary = match name {
                "craft" => "按需求创建界面",
                "shape" => "规划界面与交互",
                "init" => "记录产品背景与目标",
                "document" => "从现有代码整理设计规范",
                "extract" => "提取可复用的设计变量和组件",
                "critique" => "评审体验并评分",
                "audit" => "检查无障碍、性能和响应式布局",
                "polish" => "打磨上线前的界面细节",
                "bolder" => "增强视觉表现力",
                "quieter" => "减弱过强的视觉刺激",
                "distill" => "精简界面，突出核心内容",
                "harden" => "处理异常、多语言和边界情况",
                "onboard" => "设计首次使用引导和空状态",
                "animate" => "为交互添加动效",
                "colorize" => "为单色界面搭配色彩",
                "typeset" => "优化字体、层级和阅读节奏",
                "layout" => "调整间距和视觉层级",
                "delight" => "增添有趣的交互细节",
                "overdrive" => "探索更大胆的视觉效果",
                "clarify" => "改进界面文案和错误提示",
                "adapt" => "适配不同设备与屏幕",
                "optimize" => "诊断并改善界面性能",
                "live" => "在浏览器中选取元素并调整设计",
                "generate" => "为指定元素生成设计变体",
                _ => source,
            };
            Some(json!({
                "name": name,
                "description": summary,
                "deprecated": source.to_ascii_lowercase().contains("deprecated")
            }))
        })
        .collect()
}

fn merge_skill_catalog(dir: &Path, external: Vec<Value>) -> Result<Vec<Value>> {
    use std::{
        collections::{HashMap, HashSet},
        hash::{DefaultHasher, Hash, Hasher},
    };
    let mut seen_paths = HashSet::new();
    let mut seen_local_builtins = HashSet::new();
    let mut skills = Vec::new();
    for mut s in external {
        let Some(raw_path) = s["path"].as_str().filter(|p| !p.is_empty()) else {
            continue;
        };
        let path_buf = PathBuf::from(raw_path);
        let canon = fs::canonicalize(&path_buf).unwrap_or_else(|_| path_buf.clone());
        if !seen_paths.insert(canon) {
            continue;
        }
        let name = crate::skills::sanitize_name(field(&s, "name")?);
        if name.is_empty() {
            continue;
        }
        if name == "impeccable"
            && let Ok(markdown) = fs::read_to_string(&path_buf)
        {
            s["workflows"] = json!(impeccable_workflows(&markdown));
        }
        s["name"] = json!(name.clone());
        if crate::skills::is_builtin(&name) {
            if crate::skills::is_repo_local(dir, &path_buf) && seen_local_builtins.insert(name) {
                skills.push(s);
            }
            continue;
        }
        skills.push(s);
    }
    let mut counts = HashMap::new();
    for s in &skills {
        *counts.entry(field(s, "name")?.to_owned()).or_insert(0usize) += 1;
    }
    for s in &mut skills {
        let name = field(s, "name")?;
        if counts[name] > 1 {
            let mut hash = DefaultHasher::new();
            field(s, "path")?.hash(&mut hash);
            s["name"] = json!(format!("{name}-{:08x}", hash.finish() as u32));
        }
    }
    for builtin in crate::skills::BUILTIN {
        if !seen_local_builtins.contains(builtin.name) {
            skills.push(json!({
                "name": builtin.name,
                "description": builtin.description,
            }));
        }
    }
    skills.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(skills)
}

struct SkillCatalogCache {
    dir: PathBuf,
    state_dir: Option<PathBuf>,
    time: std::time::Instant,
    skills: Vec<Value>,
}

static SKILL_CACHE: std::sync::LazyLock<std::sync::Mutex<Option<SkillCatalogCache>>> =
    std::sync::LazyLock::new(std::sync::Mutex::default);

pub(crate) fn user_skill_roots(st: Option<&State>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(st) = st {
        roots.push(st.dir.join("user-skills"));
    }
    let codex_cfg = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")));
    if let Some(root) = codex_cfg {
        roots.push(root.join("skills"));
    }
    if let Some(home) = std::env::home_dir() {
        roots.push(home.join(".agents").join("skills"));
    }
    roots
}

pub(crate) fn skills_for_state(
    st: Option<&State>,
    dir: &Path,
    refresh: bool,
) -> Result<Vec<Value>> {
    use std::time::{Duration, Instant};
    let state_dir = st.map(|s| s.dir.clone());
    let mut cache = SKILL_CACHE.lock().expect("skill catalog lock poisoned");
    if !refresh
        && let Some(c) = cache.as_ref()
        && c.dir == dir
        && c.state_dir == state_dir
        && c.time.elapsed() < Duration::from_secs(60)
    {
        return Ok(c.skills.clone());
    }
    let mut external = Vec::new();
    for local_root in crate::skills::repo_skill_roots(dir) {
        external.extend(crate::skills::scan_skills_dir(&local_root)?);
    }
    for user_root in user_skill_roots(st) {
        external.extend(crate::skills::scan_skills_dir(&user_root)?);
    }
    if let Some(st) = st {
        match crate::skills::codex_catalog(st, dir, refresh) {
            Ok(catalog) => external.extend(catalog),
            Err(e) => {
                log::warn!("读取 Codex 技能目录失败，使用内置与本地技能目录: {e:#}");
            }
        }
    }
    let skills = merge_skill_catalog(dir, external)?;
    *cache = Some(SkillCatalogCache {
        dir: dir.to_owned(),
        state_dir,
        time: Instant::now(),
        skills: skills.clone(),
    });
    Ok(skills)
}

/// Resolves a `$skill` body checking repo-local skills -> task-isolated skill dirs -> built-ins -> user-level skills.
pub(crate) fn resolve_skill_body(
    st: Option<&State>,
    repo_roots: &[&Path],
    isolated_skill_dirs: &[&Path],
    name: &str,
) -> Result<Option<String>> {
    for repo in repo_roots {
        for local_dir in crate::skills::repo_skill_roots(repo) {
            if let Some((_, body)) = crate::skills::find_in_root(&local_dir, name)? {
                return Ok(Some(body));
            }
        }
    }
    for isolated in isolated_skill_dirs {
        if let Some((dir, body)) = crate::skills::find_in_root(isolated, name)? {
            return Ok(Some(format!(
                "[任务隔离技能目录: {}]\n{body}",
                dir.display()
            )));
        }
    }
    if let Some(body) = crate::skills::builtin_body(name) {
        return Ok(Some(body));
    }
    for user_root in user_skill_roots(st) {
        if let Some((dir, body)) = crate::skills::find_in_root(&user_root, name)? {
            return Ok(Some(format!("[技能目录: {}]\n{body}", dir.display())));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::board::{
        self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind,
    };

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let img = RgbImage::from_pixel(width, height, Rgb([20, 140, 200]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png)
            .expect("encode test png");
        out.into_inner()
    }

    #[test]
    fn board_file_preview_supports_original_thumbnail_binary_and_check_scope() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        let png_bytes = sample_png(320, 200);
        let png_att =
            board::attachments::validate_attachment_bytes("preview.png", "", png_bytes.clone())?;
        let txt_att =
            board::attachments::validate_attachment_bytes("log.txt", "", b"hello".to_vec())?;

        let post = st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo-preview')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo-preview', 'preview', 'running', 1, 'main', 'base')",
                [],
            )?;
            board::create_post_with_attachments(
                db,
                &BoardPostInput {
                    requirement: "s1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: "preview test".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &[png_att, txt_att],
                &BoardCircuitLimits::default(),
            )
        })?;
        let img_handle = &post.attachments[0].path;
        let txt_handle = &post.attachments[1].path;

        // Original JSON preview returns exact PNG payload.
        let orig = attachment(&st, "/attachments/preview", &json!({ "path": img_handle }))?;
        assert_eq!(orig["mime"], "image/png");
        assert_eq!(
            orig["dataUrl"],
            format!("data:image/png;base64,{}", STANDARD.encode(&png_bytes))
        );

        // Thumbnail JSON preview resizes down to maxDimension.
        let thumb = attachment(
            &st,
            "/attachments/preview",
            &json!({ "path": img_handle, "maxDimension": 120 }),
        )?;
        let thumb_url = thumb["dataUrl"].as_str().expect("thumb dataUrl");
        let (_, thumb_b64) = thumb_url.split_once(";base64,").expect("dataUrl base64");
        let thumb_decoded = image::load_from_memory(&STANDARD.decode(thumb_b64)?)?;
        assert!(thumb_decoded.width() <= 120 && thumb_decoded.height() <= 120);

        // Binary thumbnail preview frames [mime_len][mime][bytes].
        let crate::remote_storage::Response::Binary(packed) = preview_response(
            &st,
            &json!({ "path": img_handle, "maxDimension": 96, "binary": true }),
            true,
        )?
        else {
            panic!("expected binary thumbnail response");
        };
        let mime_len = usize::from(packed[0]);
        let packed_mime = std::str::from_utf8(&packed[1..1 + mime_len])?;
        assert!(packed_mime.starts_with("image/"));
        let packed_img = image::load_from_memory(&packed[1 + mime_len..])?;
        assert!(packed_img.width() <= 96 && packed_img.height() <= 96);

        // Non-image, empty ID, and missing ID are rejected.
        assert!(attachment(&st, "/attachments/preview", &json!({ "path": txt_handle })).is_err());
        assert!(attachment(&st, "/attachments/preview", &json!({ "path": "board-file:" })).is_err());
        assert!(
            attachment(
                &st,
                "/attachments/preview",
                &json!({ "path": "board-file:missing" })
            )
            .is_err()
        );

        // check_attachments validates board-file:<id> existence and root/requirement scoping.
        let checked = check_attachments(
            &st,
            &json!({
                "root": "/repo-preview",
                "requirement": "s1",
                "paths": [img_handle, txt_handle, "board-file:missing"]
            }),
        )?;
        assert_eq!(checked["results"][0]["available"], true);
        assert_eq!(checked["results"][1]["available"], true);
        assert_eq!(checked["results"][2]["available"], false);

        let wrong_scope = check_attachments(
            &st,
            &json!({
                "root": "/repo-preview",
                "requirement": "s-other",
                "paths": [img_handle]
            }),
        )?;
        assert_eq!(wrong_scope["results"][0]["available"], false);
        Ok(())
    }

    #[test]
    fn parse_local_path_handles_file_urls_windows_unix_and_rejects_unsafe_inputs() {
        let abs_cases = [
            ("file:///D:/path/img.png", "D:/path/img.png"),
            ("file://localhost/D:/path/img.png", "D:/path/img.png"),
            (
                "file://LOCALHOST/D:/path/img.png?v=1#L10-L20",
                "D:/path/img.png",
            ),
            ("file://D:/path/img.png", "D:/path/img.png"),
            (
                "file:///D%3A/my%20dir/%E4%B8%AD%E6%96%87.png?raw=1#fig",
                "D:/my dir/中文.png",
            ),
            (
                "file:///Users/alice/shot%201.png#L5",
                "/Users/alice/shot 1.png",
            ),
            (
                "file:///Users/alice/file%231.png#L5",
                "/Users/alice/file#1.png",
            ),
            ("/D:/path/img.png", "D:/path/img.png"),
            ("/d:/path/doc.md#L10-L20", "d:/path/doc.md"),
            ("D:/path/img.png?v=2#top", "D:/path/img.png"),
            (r"D:\path\img.png#L10", r"D:\path\img.png"),
            ("/Users/alice/img.png#heading", "/Users/alice/img.png"),
        ];
        for (input, expected) in abs_cases {
            let parsed = parse_local_path(input)
                .unwrap_or_else(|e| panic!("expected ok for {input:?}: {e:#}"));
            assert_eq!(
                parsed,
                ParsedLocalPath::Absolute(PathBuf::from(expected)),
                "input {input:?}"
            );
        }

        let rel_cases = [
            ("assets/a.png", "assets/a.png"),
            ("./.local/out.png?raw=1#L1", ".local/out.png"),
            ("assets/my%20shot.png", "assets/my shot.png"),
            (r"assets\sub\a.png", "assets/sub/a.png"),
            ("README.md:42", "README.md:42"),
            ("App.tsx:10-20", "App.tsx:10-20"),
            ("App.tsx:10-L20", "App.tsx:10-L20"),
            ("Cargo.toml:15", "Cargo.toml:15"),
            ("Makefile:8", "Makefile:8"),
            ("main.rs:10:5", "main.rs:10:5"),
            ("README.md:42#top", "README.md:42"),
        ];
        for (input, expected) in rel_cases {
            let parsed = parse_local_path(input)
                .unwrap_or_else(|e| panic!("expected relative ok for {input:?}: {e:#}"));
            assert_eq!(
                parsed,
                ParsedLocalPath::Relative(PathBuf::from(expected)),
                "input {input:?}"
            );
        }

        for rejected in [
            "",
            "   ",
            "#anchor",
            "file://evil.example/share/img.png",
            "file:////host/share/img.png",
            "file:///%5C%5Chost%5Cshare%5Cimg.png",
            "file:relative.png",
            "file:///D:/a%00b.png",
            "file:///D:/%FF.png",
            r"\\host\share\img.png",
            "//host/share/img.png",
            "//cdn.example.com/assets/logo.png",
            r"\\?\UNC\host\share\img.png",
            "//?/UNC/host/share/img.png",
            r"\\.\PhysicalDrive0",
            "//./PhysicalDrive0",
            r"\\?\D:\path\img.png",
            r"\\?\D:\path\img.png?v=1",
            "//?/D:/path/img.png",
            r"\/host/share/img.png",
            r"/\host\share\img.png",
            "%5C%5Chost%5Cshare%5Cimg.png",
            "%2F%2Fcdn.example.com/logo.png",
            "http://example.com/a.png",
            "https://example.com/a.png",
            "custom://123/path",
            "custom:payload",
            "javascript:alert(1)",
            "vbscript:1",
            "jscript:1",
            "livescript:1",
            "mocha:1",
            "data:image/png;base64,abc",
            "blob:1",
            "about:blank",
            "chrome:1",
            "ms-msdt:1",
            "cmd:10",
            "shell:42",
            "mailto:a@b.com",
            "tel:12345",
            "sms:10086",
            "urn:123",
            "geo:1,2",
            "sip:1",
            "sips:1",
            "ftp:1",
            "ssh:1",
            "git:1",
            "repo-file:123",
            "board-file:123",
            "../outside.png",
            "assets/../../outside.png",
            "assets/%2e%2e/outside.png",
            ".git/config",
            ".git/fake.png",
            "sub/.GIT/logo.png",
            "%2egit/logo.png",
            "D:relative.png",
            "D:10",
        ] {
            assert!(
                parse_local_path(rejected).is_err(),
                "expected rejection for {rejected:?}"
            );
        }
    }

    #[test]
    fn preview_response_supports_file_url_and_worktree_priority_relative_paths() -> Result<()> {
        let base = tempfile::tempdir()?;
        let state_dir = base.path().join("state");
        let st = State::open(&state_dir)?;

        let repo = base.path().join("demo-repo");
        let wt_parent = base.path().join(".worktrees").join("demo-repo");
        let cand_wt = wt_parent.join("candidate-11111111");
        let worker_wt = wt_parent.join("worker-22222222");
        let outside = base.path().join("outside").join("my shots");
        fs::create_dir_all(repo.join("assets"))?;
        fs::create_dir_all(repo.join(".git"))?;
        fs::create_dir_all(cand_wt.join("assets"))?;
        fs::create_dir_all(worker_wt.join("assets"))?;
        fs::create_dir_all(&outside)?;

        let root_png = sample_png(64, 64);
        let cand_png = sample_png(128, 80);
        let worker_png = sample_png(96, 96);
        let outside_png = sample_png(260, 140);

        fs::write(repo.join("assets").join("shared.png"), &root_png)?;
        fs::write(repo.join("assets").join("root-only.png"), &root_png)?;
        fs::write(repo.join(".git").join("hidden.png"), &root_png)?;
        fs::write(repo.join("notes.txt"), "plain")?;
        fs::write(cand_wt.join("assets").join("shared.png"), &cand_png)?;
        fs::write(worker_wt.join("assets").join("worker-only.png"), &worker_png)?;
        let outside_file = outside.join("图 1.png");
        fs::write(&outside_file, &outside_png)?;

        let repo_canon = canonicalize_local_path(&repo)?;
        let cand_canon = canonicalize_local_path(&cand_wt)?;
        let worker_canon = canonicalize_local_path(&worker_wt)?;
        let outside_canon = canonicalize_local_path(&outside_file)?;

        let repo_str = repo_canon.to_string_lossy().into_owned();
        let cand_str = cand_canon.to_string_lossy().into_owned();
        let worker_str = worker_canon.to_string_lossy().into_owned();

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&repo_str])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,dir)
                 VALUES('s1',?,'preview','running',1,'main','base',?)",
                rusqlite::params![&repo_str, &cand_str],
            )?;
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,task) VALUES('wt-cand','s1',?,'base',NULL)",
                [&cand_str],
            )?;
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,task) VALUES('wt-work','s1',?,'base','t1')",
                [&worker_str],
            )?;
            Ok(())
        })?;

        // Candidate worktree takes priority over repository root for relative paths.
        let shared = attachment(
            &st,
            "/attachments/preview",
            &json!({ "path": "assets/shared.png", "root": repo_str, "requirement": "s1" }),
        )?;
        assert_eq!(
            shared["dataUrl"],
            format!("data:image/png;base64,{}", STANDARD.encode(&cand_png))
        );

        // Session managed worker worktree resolves when absent from candidate worktree.
        let worker_res = attachment(
            &st,
            "/attachments/preview",
            &json!({ "path": "./assets/worker-only.png", "root": repo_str, "requirement": "s1" }),
        )?;
        assert_eq!(
            worker_res["dataUrl"],
            format!("data:image/png;base64,{}", STANDARD.encode(&worker_png))
        );

        // Falls back to repository root when absent from session worktrees.
        let root_res = attachment(
            &st,
            "/attachments/preview",
            &json!({ "path": "assets/root-only.png", "root": repo_str, "requirement": "s1" }),
        )?;
        assert_eq!(
            root_res["dataUrl"],
            format!("data:image/png;base64,{}", STANDARD.encode(&root_png))
        );

        // file:// URL with percent-encoded UTF-8, spaces, query, and fragment works for JSON,
        // thumbnail, and binary frames.
        let file_url = url::Url::from_file_path(&outside_canon)
            .expect("valid file url")
            .to_string();
        let url_with_frag = format!("{file_url}?v=1#L10-L20");
        let localhost_url = file_url.replacen("file:///", "file://localhost/", 1);
        for variant in [&url_with_frag, &localhost_url] {
            let res = attachment(&st, "/attachments/preview", &json!({ "path": variant }))?;
            assert_eq!(res["mime"], "image/png");
            assert_eq!(
                res["dataUrl"],
                format!("data:image/png;base64,{}", STANDARD.encode(&outside_png))
            );
        }

        let crate::remote_storage::Response::Binary(packed) = preview_response(
            &st,
            &json!({ "path": url_with_frag, "maxDimension": 100, "binary": true }),
            true,
        )?
        else {
            panic!("expected binary response");
        };
        let mime_len = usize::from(packed[0]);
        let decoded = image::load_from_memory(&packed[1 + mime_len..])?;
        assert!(decoded.width() <= 100 && decoded.height() <= 100);

        #[cfg(windows)]
        {
            let slash_drive = format!("/{}", outside_canon.to_string_lossy().replace('\\', "/"));
            let win_res = attachment(&st, "/attachments/preview", &json!({ "path": slash_drive }))?;
            assert_eq!(win_res["mime"], "image/png");
        }

        // Reject traversal, .git internals, and non-image files.
        for bad in [
            json!({ "path": "../outside/my shots/图 1.png", "root": repo_str, "requirement": "s1" }),
            json!({ "path": ".git/hidden.png", "root": repo_str, "requirement": "s1" }),
            json!({ "path": repo.join(".git").join("hidden.png") }),
            json!({ "path": "notes.txt", "root": repo_str, "requirement": "s1" }),
            json!({ "path": "assets/root-only.png" }),
        ] {
            assert!(
                attachment(&st, "/attachments/preview", &bad).is_err(),
                "expected error for {bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn classify_local_open_target_distinguishes_passive_files_dirs_and_executables() {
        assert_eq!(
            classify_local_open_target(Path::new("/tmp/docs"), true),
            LocalOpenAction::Open
        );
        for bundle in ["Evil.app", "Run.workflow", "Inst.pkg"] {
            assert_eq!(
                classify_local_open_target(Path::new(bundle), true),
                LocalOpenAction::Reveal,
                "bundle {bundle}"
            );
        }
        for passive in [
            "README.md",
            "guide.markdown",
            "notes.txt",
            "build.log",
            "report.PDF",
            "table.csv",
            "config.json",
            "ci.yaml",
            "ci.yml",
            "Cargo.toml",
            "pom.xml",
            "icon.svg",
            "shot.PNG",
            "photo.jpg",
            "photo.jpeg",
            "anim.webp",
            "anim.gif",
            "img.bmp",
        ] {
            assert_eq!(
                classify_local_open_target(Path::new(passive), false),
                LocalOpenAction::Open,
                "passive {passive}"
            );
        }
        for unsafe_or_unknown in [
            "app.exe",
            "run.bat",
            "run.cmd",
            "setup.ps1",
            "index.js",
            "macro.vbs",
            "setup.msi",
            "deploy.sh",
            "script.py",
            "main.rs",
            "page.html",
            "shortcut.lnk",
            "blob.unknown",
            "Makefile",
        ] {
            assert_eq!(
                classify_local_open_target(Path::new(unsafe_or_unknown), false),
                LocalOpenAction::Reveal,
                "reveal {unsafe_or_unknown}"
            );
        }
    }

    #[test]
    fn resolve_local_path_fallbacks_cover_hash_filenames_root_file_line_and_recoverable_errors()
    -> Result<()> {
        let base = tempfile::tempdir()?;
        let st = State::open(&base.path().join("state"))?;

        let repo = base.path().join("repo");
        let outside = base.path().join("outside");
        fs::create_dir_all(repo.join("assets"))?;
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir_all(&outside)?;

        let png_bytes = sample_png(48, 48);
        fs::write(repo.join("README.md"), "# readme")?;
        fs::write(repo.join("App.tsx"), "export default function App() {}")?;
        fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
        fs::write(repo.join("Makefile"), "all:\n")?;
        fs::write(repo.join("main.rs"), "fn main() {}\n")?;
        fs::write(repo.join("src").join("main.rs"), "fn main() {}\n")?;
        let rel_hash_img = repo.join("assets").join("file#1.png");
        let abs_hash_img = outside.join("file#1.png");
        fs::write(&rel_hash_img, &png_bytes)?;
        fs::write(&abs_hash_img, &png_bytes)?;

        let repo_canon = canonicalize_local_path(&repo)?;
        let repo_str = repo_canon.to_string_lossy().into_owned();
        let rel_hash_canon = canonicalize_local_path(&rel_hash_img)?;
        let abs_hash_canon = canonicalize_local_path(&abs_hash_img)?;

        // Root-level file:line / file:line-end / file:line-Lend / file:line:col relative paths
        // and nested :line:col paths resolve cleanly (including under Windows ERROR_INVALID_NAME).
        for (input, expected_rel) in [
            ("README.md:42", "README.md"),
            ("App.tsx:10-20", "App.tsx"),
            ("App.tsx:10-L20", "App.tsx"),
            ("Cargo.toml:15", "Cargo.toml"),
            ("Makefile:8", "Makefile"),
            ("main.rs:10:5", "main.rs"),
            ("src/main.rs:10:5", "src/main.rs"),
        ] {
            let resolved = resolve_local_path(&st, input, Some(&repo_str), None)
                .with_context(|| format!("input {input}"))?;
            assert_eq!(
                resolved,
                canonicalize_local_path(&repo.join(expected_rel))?,
                "input {input}"
            );
        }

        // Absolute path carrying :line:col also triggers strip_parsed_line_col fallback.
        let abs_main = canonicalize_local_path(&repo.join("src").join("main.rs"))?;
        let abs_main_with_line_col = format!("{}:10:5", abs_main.to_string_lossy());
        assert_eq!(
            resolve_local_path(&st, &abs_main_with_line_col, None, None)?,
            abs_main
        );

        // Decoded bare paths containing `#` resolve and preview for both relative and absolute paths.
        assert_eq!(
            resolve_local_path(&st, "assets/file#1.png", Some(&repo_str), None)?,
            rel_hash_canon
        );
        let abs_hash_str = abs_hash_canon.to_string_lossy().into_owned();
        assert_eq!(
            resolve_local_path(&st, &abs_hash_str, None, None)?,
            abs_hash_canon
        );
        let rel_preview = attachment(
            &st,
            "/attachments/preview",
            &json!({ "path": "assets/file#1.png", "root": repo_str }),
        )?;
        assert_eq!(
            rel_preview["dataUrl"],
            format!("data:image/png;base64,{}", STANDARD.encode(&png_bytes))
        );
        let abs_preview = attachment(
            &st,
            "/attachments/preview",
            &json!({ "path": abs_hash_str }),
        )?;
        assert_eq!(
            abs_preview["dataUrl"],
            format!("data:image/png;base64,{}", STANDARD.encode(&png_bytes))
        );

        // Unix filenames containing literal `?` resolve via unstripped literal fallback.
        #[cfg(unix)]
        {
            let rel_q_img = repo.join("assets").join("what?1.png");
            let abs_q_img = outside.join("what?1.png");
            fs::write(&rel_q_img, &png_bytes)?;
            fs::write(&abs_q_img, &png_bytes)?;
            assert_eq!(
                resolve_local_path(&st, "assets/what?1.png", Some(&repo_str), None)?,
                canonicalize_local_path(&rel_q_img)?
            );
            assert_eq!(
                resolve_local_path(&st, abs_q_img.to_str().unwrap(), None, None)?,
                canonicalize_local_path(&abs_q_img)?
            );
        }

        // Recoverable lookup classifier accepts NotFound / InvalidFilename / Windows 123
        // while refusing to swallow PermissionDenied or sandbox errors.
        assert!(is_recoverable_path_lookup_io_error(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing"
        )));
        assert!(is_recoverable_path_lookup_io_error(&std::io::Error::new(
            std::io::ErrorKind::InvalidFilename,
            "invalid name"
        )));
        #[cfg(windows)]
        assert!(is_recoverable_path_lookup_io_error(
            &std::io::Error::from_raw_os_error(123)
        ));
        assert!(!is_recoverable_path_lookup_io_error(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied"
        )));
        assert!(!is_recoverable_path_lookup_error(&anyhow::anyhow!(
            "路径位于仓库外"
        )));

        // UNC, device, verbatim, and protocol-relative paths fail immediately before I/O.
        for blocked in [
            r"\\host\share\a.png",
            "//host/share/a.png",
            "//cdn.example.com/a.png",
            r"\\.\pipe\a.png",
            "//./pipe/a.png",
            r"\\?\C:\a.png",
            "//?/C:/a.png",
            r"\\?\UNC\host\share\a.png",
            "//?/UNC/host/share/a.png",
        ] {
            assert!(
                resolve_local_path(&st, blocked, Some(&repo_str), None).is_err(),
                "expected rejection for {blocked}"
            );
            assert!(
                attachment(&st, "/attachments/preview", &json!({ "path": blocked })).is_err(),
                "expected preview rejection for {blocked}"
            );
        }

        Ok(())
    }

    #[test]
    fn classify_local_open_path_blocks_git_internals_and_allows_github_and_gitignore() -> Result<()>
    {
        let base = tempfile::tempdir()?;
        let repo = base.path().join("repo");
        let git_dir = repo.join(".git");
        let github_dir = repo.join(".github");
        fs::create_dir_all(&git_dir)?;
        fs::create_dir_all(&github_dir)?;
        let git_config = git_dir.join("config");
        let git_desc = git_dir.join("description.txt");
        let github_ci = github_dir.join("ci.yml");
        let gitignore = repo.join(".gitignore");
        fs::write(&git_config, "[core]\n")?;
        fs::write(&git_desc, "repo description\n")?;
        fs::write(&github_ci, "name: CI\n")?;
        fs::write(&gitignore, "target/\n")?;

        for blocked in [&git_dir, &git_config, &git_desc] {
            let err = classify_local_open_path(blocked).unwrap_err();
            assert!(
                err.to_string().contains("禁止访问 .git 内部文件"),
                "path {}: {err:#}",
                blocked.display()
            );
        }

        assert_eq!(classify_local_open_path(&github_dir)?, LocalOpenAction::Open);
        assert_eq!(classify_local_open_path(&github_ci)?, LocalOpenAction::Open);
        assert_eq!(
            classify_local_open_path(&gitignore)?,
            LocalOpenAction::Reveal
        );
        Ok(())
    }
}
