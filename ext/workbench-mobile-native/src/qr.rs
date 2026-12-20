//! PNG/JPEG dimension-guarded decoding and QR pairing link extraction.

use anyhow::{Result, anyhow, bail, ensure};
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use std::io::Cursor;
use workbench_protocol::{PairLink, parse_pair_link};

/// Maximum accepted QR image file size in bytes (8 MiB).
pub const MAX_QR_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum accepted QR image resolution in pixels before pixel allocation.
pub const MAX_QR_PIXELS: u64 = 4_000_000;
/// Maximum internal decoder allocation budget in bytes (64 MiB).
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
/// Minimum edge length before 2x box downsampling keeps enough pixels per QR module.
const MIN_DOWNSAMPLE_EDGE: usize = 96;
/// Center ROI numerator/denominator (65%) matching the mobile viewfinder crop.
const CENTER_ROI_NUM: usize = 65;
const CENTER_ROI_DEN: usize = 100;
/// Minimum cropped ROI edge length in pixels.
const MIN_ROI_EDGE: usize = 48;
/// Maximum edge length to run full-frame contrast/sharpen directly before using the 2x plane.
const MAX_DIRECT_ENHANCE_EDGE: usize = 720;

#[derive(Clone, Copy)]
enum Polarity {
    Normal,
    Inverted,
}

struct GrayPlane {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl GrayPlane {
    fn from_dynamic_image(decoded: DynamicImage) -> Self {
        match decoded {
            DynamicImage::ImageLuma8(luma) => {
                let (w, h) = luma.dimensions();
                Self {
                    width: w as usize,
                    height: h as usize,
                    pixels: luma.into_raw(),
                }
            }
            DynamicImage::ImageRgb8(rgb) => {
                let (w, h) = rgb.dimensions();
                let raw = rgb.into_raw();
                let mut pixels = Vec::with_capacity((w as usize) * (h as usize));
                for px in raw.chunks_exact(3) {
                    let luma = (77u32 * u32::from(px[0])
                        + 150u32 * u32::from(px[1])
                        + 29u32 * u32::from(px[2]))
                        >> 8;
                    pixels.push(luma as u8);
                }
                Self {
                    width: w as usize,
                    height: h as usize,
                    pixels,
                }
            }
            DynamicImage::ImageLumaA8(la) => {
                let (w, h) = la.dimensions();
                let raw = la.into_raw();
                let mut pixels = Vec::with_capacity((w as usize) * (h as usize));
                for px in raw.chunks_exact(2) {
                    let luma = u32::from(px[0]);
                    let alpha = u32::from(px[1]);
                    let grey = ((luma * alpha + 255 * (255 - alpha)) / 255) as u8;
                    pixels.push(grey);
                }
                Self {
                    width: w as usize,
                    height: h as usize,
                    pixels,
                }
            }
            other => {
                let rgba = other.into_rgba8();
                let (w, h) = rgba.dimensions();
                let raw = rgba.into_raw();
                let mut pixels = Vec::with_capacity((w as usize) * (h as usize));
                for px in raw.chunks_exact(4) {
                    // Composite alpha over white so transparent QR quiet zones stay bright.
                    let luma = (77u32 * u32::from(px[0])
                        + 150u32 * u32::from(px[1])
                        + 29u32 * u32::from(px[2]))
                        >> 8;
                    let alpha = u32::from(px[3]);
                    let grey = ((luma * alpha + 255 * (255 - alpha)) / 255) as u8;
                    pixels.push(grey);
                }
                Self {
                    width: w as usize,
                    height: h as usize,
                    pixels,
                }
            }
        }
    }

    fn downsample_2x(&self) -> Option<Self> {
        if self.width < MIN_DOWNSAMPLE_EDGE || self.height < MIN_DOWNSAMPLE_EDGE {
            return None;
        }
        let out_w = self.width / 2;
        let out_h = self.height / 2;
        let mut pixels = Vec::with_capacity(out_w * out_h);
        for y in 0..out_h {
            let row0 = &self.pixels[(y * 2) * self.width..(y * 2 + 1) * self.width];
            let row1 = &self.pixels[(y * 2 + 1) * self.width..(y * 2 + 2) * self.width];
            for x in 0..out_w {
                let x2 = x * 2;
                let sum = u32::from(row0[x2])
                    + u32::from(row0[x2 + 1])
                    + u32::from(row1[x2])
                    + u32::from(row1[x2 + 1]);
                pixels.push(((sum + 2) >> 2) as u8);
            }
        }
        Some(Self {
            width: out_w,
            height: out_h,
            pixels,
        })
    }

    fn center_roi(&self) -> Option<Self> {
        let roi_w = self.width * CENTER_ROI_NUM / CENTER_ROI_DEN;
        let roi_h = self.height * CENTER_ROI_NUM / CENTER_ROI_DEN;
        if roi_w < MIN_ROI_EDGE
            || roi_h < MIN_ROI_EDGE
            || (roi_w >= self.width && roi_h >= self.height)
        {
            return None;
        }
        let x0 = (self.width - roi_w) / 2;
        let y0 = (self.height - roi_h) / 2;
        let mut pixels = Vec::with_capacity(roi_w * roi_h);
        for y in y0..(y0 + roi_h) {
            let start = y * self.width + x0;
            pixels.extend_from_slice(&self.pixels[start..start + roi_w]);
        }
        Some(Self {
            width: roi_w,
            height: roi_h,
            pixels,
        })
    }

    fn contrast_stretch(&self) -> Option<Self> {
        let total = self.pixels.len();
        if total == 0 {
            return None;
        }
        let mut hist = [0usize; 256];
        for &p in &self.pixels {
            hist[usize::from(p)] += 1;
        }
        let min_v = hist.iter().position(|&c| c > 0)?;
        let max_v = hist.iter().rposition(|&c| c > 0)?;
        if max_v <= min_v {
            return None;
        }
        let clip = total / 100;
        let mut acc = 0usize;
        let mut lo = min_v;
        for (v, &count) in hist.iter().enumerate() {
            acc += count;
            if acc > clip {
                lo = v;
                break;
            }
        }
        acc = 0;
        let mut hi = max_v;
        for (v, &count) in hist.iter().enumerate().rev() {
            acc += count;
            if acc > clip {
                hi = v;
                break;
            }
        }
        if hi <= lo + 8 {
            lo = min_v;
            hi = max_v;
        }
        let span = hi - lo;
        if span == 0 {
            return None;
        }
        let mut lut = [0u8; 256];
        for (v, out) in lut.iter_mut().enumerate() {
            *out = if v <= lo {
                0
            } else if v >= hi {
                255
            } else {
                (((v - lo) * 255 + span / 2) / span) as u8
            };
        }
        let pixels = self.pixels.iter().map(|&p| lut[usize::from(p)]).collect();
        Some(Self {
            width: self.width,
            height: self.height,
            pixels,
        })
    }

    fn mild_sharpen(&self) -> Self {
        if self.width < 3 || self.height < 3 {
            return Self {
                width: self.width,
                height: self.height,
                pixels: self.pixels.clone(),
            };
        }
        let w = self.width;
        let h = self.height;
        let mut out = self.pixels.clone();
        for y in 1..(h - 1) {
            let prev = &self.pixels[(y - 1) * w..y * w];
            let curr = &self.pixels[y * w..(y + 1) * w];
            let next = &self.pixels[(y + 1) * w..(y + 2) * w];
            let dst = &mut out[y * w..(y + 1) * w];
            for x in 1..(w - 1) {
                let sum = i32::from(prev[x - 1])
                    + i32::from(prev[x])
                    + i32::from(prev[x + 1])
                    + i32::from(curr[x - 1])
                    + i32::from(curr[x])
                    + i32::from(curr[x + 1])
                    + i32::from(next[x - 1])
                    + i32::from(next[x])
                    + i32::from(next[x + 1]);
                // Unsharp mask (k = 1.5 against 3x3 box mean): (15 * center - sum3x3 + 3) / 6.
                let sharpened = (15 * i32::from(curr[x]) - sum + 3) / 6;
                dst[x] = sharpened.clamp(0, 255) as u8;
            }
        }
        Self {
            width: w,
            height: h,
            pixels: out,
        }
    }
}

fn try_decode_plane(
    plane: &GrayPlane,
    polarity: Polarity,
    first_parse_err: &mut Option<anyhow::Error>,
) -> Option<PairLink> {
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(plane.width, plane.height, |x, y| {
            let px = plane.pixels[y * plane.width + x];
            match polarity {
                Polarity::Normal => px,
                Polarity::Inverted => 255 - px,
            }
        });
    for candidate in prepared.detect_grids() {
        if let Ok((_meta, content)) = candidate.decode() {
            match parse_pair_link(&content) {
                Ok(link) => return Some(link),
                Err(err) => {
                    if first_parse_err.is_none() {
                        *first_parse_err = Some(err);
                    }
                }
            }
        }
    }
    None
}

/// Decodes a PNG or JPEG image and validates the embedded `workbench://pair` QR payload.
///
/// Enforces file size (`<= 8 MiB`), magic bytes, and pixel count (`<= 4_000_000`)
/// before allocating decoded pixel buffers.
///
/// # Errors
/// Returns an error with the localized Chinese message matching the mobile UI contract
/// if the image is oversized, invalid, unsupported, contains no QR code, or does not
/// encode a valid pairing link.
pub fn decode_qr_pair_link_sync(bytes: &[u8]) -> Result<PairLink> {
    ensure!(bytes.len() <= MAX_QR_FILE_BYTES, "二维码图片过大");

    let format = if bytes.starts_with(&[0x89, 0x50]) {
        ensure!(bytes.len() >= 24, "PNG 图片无效");
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        ensure!(
            u64::from(w).saturating_mul(u64::from(h)) <= MAX_QR_PIXELS,
            "二维码图片过大"
        );
        ImageFormat::Png
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        ImageFormat::Jpeg
    } else {
        bail!("请选择 PNG 或 JPEG 格式的二维码");
    };

    let header_reader = ImageReader::with_format(Cursor::new(bytes), format);
    let (w, h) = header_reader.into_dimensions().map_err(|_| {
        if format == ImageFormat::Png {
            anyhow!("PNG 图片无效")
        } else {
            anyhow!("JPEG 图片无效")
        }
    })?;
    ensure!(
        w > 0 && h > 0 && u64::from(w).saturating_mul(u64::from(h)) <= MAX_QR_PIXELS,
        "二维码图片过大"
    );

    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| {
        if format == ImageFormat::Png {
            anyhow!("PNG 图片无效")
        } else {
            anyhow!("JPEG 图片无效")
        }
    })?;

    let full = GrayPlane::from_dynamic_image(decoded);
    let mut first_parse_err = None;

    // 1. Original grayscale.
    if let Some(link) = try_decode_plane(&full, Polarity::Normal, &mut first_parse_err) {
        return Ok(link);
    }

    // 2. 2x box downsample to suppress screen moire and mild defocus.
    let down2 = full.downsample_2x();
    if let Some(plane) = &down2
        && let Some(link) = try_decode_plane(plane, Polarity::Normal, &mut first_parse_err)
    {
        return Ok(link);
    }

    // 3. Center ~65% ROI crop matching viewfinder to exclude background clutter.
    let roi = full.center_roi();
    if let Some(plane) = &roi
        && let Some(link) = try_decode_plane(plane, Polarity::Normal, &mut first_parse_err)
    {
        return Ok(link);
    }

    // 4. Contrast stretch and mild sharpen (ROI first, then full or 2x downsampled).
    if let Some(plane) = &roi
        && let Some(enhanced) = plane.contrast_stretch().map(|s| s.mild_sharpen())
        && let Some(link) = try_decode_plane(&enhanced, Polarity::Normal, &mut first_parse_err)
    {
        return Ok(link);
    }
    let wide = if full.width.max(full.height) <= MAX_DIRECT_ENHANCE_EDGE {
        &full
    } else {
        down2.as_ref().unwrap_or(&full)
    };
    if let Some(enhanced) = wide.contrast_stretch().map(|s| s.mild_sharpen())
        && let Some(link) = try_decode_plane(&enhanced, Polarity::Normal, &mut first_parse_err)
    {
        return Ok(link);
    }

    // 5. Inverted polarity fallback for light-on-dark QR codes.
    if let Some(link) = try_decode_plane(&full, Polarity::Inverted, &mut first_parse_err) {
        return Ok(link);
    }
    if let Some(plane) = &roi
        && let Some(link) = try_decode_plane(plane, Polarity::Inverted, &mut first_parse_err)
    {
        return Ok(link);
    }
    if let Some(plane) = &down2
        && let Some(link) = try_decode_plane(plane, Polarity::Inverted, &mut first_parse_err)
    {
        return Ok(link);
    }

    if let Some(err) = first_parse_err {
        return Err(err);
    }
    bail!("未识别到二维码，请选择完整的 PC 配对码")
}
