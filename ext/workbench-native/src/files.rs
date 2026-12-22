use crate::state::{State, field, id};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, Rgb, RgbImage,
    codecs::jpeg::JpegEncoder, metadata::Orientation,
};
use nsh_core::prelude::{JsError, JsObject, PropEnum, blocking, module};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs,
    io::{BufRead, BufReader, Cursor, Seek},
    path::{Component, Path, PathBuf},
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
    let p = Path::new(path);
    if !want_binary && max_dimension == 0 {
        let (data, mime, _) = content(p)?;
        ensure!(mime.starts_with("image/"), "文件不是图片");
        return Ok(crate::remote_storage::Response::Json(
            json!({"mime":mime,"dataUrl":format!("data:{mime};base64,{data}")}),
        ));
    }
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
                    "SELECT EXISTS(
                        SELECT 1 FROM message_files f
                        JOIN messages m ON m.id = f.message
                        JOIN sessions s ON s.id = m.requirement
                        WHERE f.id = ?
                          AND (? IS NULL OR s.root = ?)
                          AND (? IS NULL OR m.requirement = ?)
                    )",
                )?;
                for fid in repo_ids {
                    let exists: bool = stmt.query_row(
                        rusqlite::params![fid, root, root, requirement, requirement],
                        |r| r.get(0),
                    )?;
                    if exists {
                        found_repo.insert(fid.to_owned());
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
}
