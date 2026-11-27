//! PNG/BMP image codecs and a simple RGBA buffer, implemented from scratch.

use ferrum_compress as compress;

mod apng;
mod gif;
mod jpeg;
pub mod metadata;

pub use apng::{Animation, AnimationFrame, decode_animation};
pub use metadata::{Metadata, apply_orientation, decode_oriented, parse_metadata};

/// Hard ceiling for a single decoded dimension. Keeps hostile headers from
/// turning a tiny file into a multi-gigabyte allocation.
const MAX_DIM: usize = 1 << 15;
/// Hard ceiling for decoded pixel count (256 MiB of RGBA at the limit).
const MAX_PIXELS: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Image { pub width: usize, pub height: usize, pub data: Vec<u8> }
impl Image {
    pub fn new(width: usize, height: usize) -> Self { Self { width, height, data: vec![0; width * height * 4] } }
    pub fn set(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = (y * self.width + x) * 4;
            self.data[i..i + 4].copy_from_slice(&rgba);
        }
    }
    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        if x >= self.width || y >= self.height { return [0; 4]; }
        let i = (y * self.width + x) * 4;
        self.data[i..i + 4].try_into().unwrap()
    }
    /// Nearest-neighbour resize; browsers need this to fit images into layout boxes.
    pub fn resize_nearest(&self, width: usize, height: usize) -> Image {
        let mut out = Image::new(width, height);
        for y in 0..height {
            let sy = (y * self.height / height.max(1)).min(self.height.saturating_sub(1));
            for x in 0..width {
                let sx = (x * self.width / width.max(1)).min(self.width.saturating_sub(1));
                out.data[(y * width + x) * 4..(y * width + x) * 4 + 4]
                    .copy_from_slice(&self.data[(sy * self.width + sx) * 4..(sy * self.width + sx) * 4 + 4]);
            }
        }
        out
    }
    pub fn blend(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        let old = self.get(x, y);
        let a = rgba[3] as u16;
        let mix = |c: u8, b: u8| -> u8 { ((c as u16 * a + b as u16 * (255 - a)) / 255) as u8 };
        self.set(x, y, [mix(rgba[0], old[0]), mix(rgba[1], old[1]), mix(rgba[2], old[2]), (a + old[3] as u16 * (255 - a) / 255) as u8]);
    }
}

#[derive(Debug)]
pub enum ImageError { Parse(String), Unsupported(String), Checksum }
impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "image error: {self:?}") }
}
impl std::error::Error for ImageError {}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") { return decode_png(data); }
    if data.starts_with(b"BM") { return decode_bmp(data); }
    if data.starts_with(&[0xff, 0xd8]) { return decode_jpeg(data); }
    if data.starts_with(b"GIF8") { return decode_gif(data); }
    if data.len() > 16 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" { return decode_webp(data); }
    Err(ImageError::Unsupported("unknown image format".into()))
}

pub fn decode_jpeg(data: &[u8]) -> Result<Image, ImageError> { jpeg::decode(data) }

pub fn decode_gif(data: &[u8]) -> Result<Image, ImageError> { gif::decode(data) }

/// WebP is sniffed carefully before rejecting it: callers get a precise
/// reason instead of a generic "unknown format" error. VP8 lossy and VP8X
/// containers (including animated WebP) are recognised but not decoded.
pub fn decode_webp(data: &[u8]) -> Result<Image, ImageError> {
    if data.len() < 16 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err(ImageError::Parse("bad WebP container".into()));
    }
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let fourcc = &data[pos..pos + 4];
        let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let end = pos + 8 + len + (len & 1);
        if end > data.len() { return Err(ImageError::Parse("truncated WebP chunk".into())); }
        match fourcc {
            b"VP8 " => return Err(ImageError::Unsupported("WebP VP8 lossy requires a dedicated decoder".into())),
            b"VP8L" => return Err(ImageError::Unsupported("WebP VP8L lossless requires a dedicated decoder".into())),
            b"VP8X" => return Err(ImageError::Unsupported("WebP VP8X (extended/animated) is not decoded".into())),
            _ => {}
        }
        pos = end;
    }
    Err(ImageError::Unsupported("WebP has no image chunk".into()))
}

fn be32(b: &[u8]) -> usize { u32::from_be_bytes(b.try_into().unwrap()) as usize }
fn le16(b: &[u8]) -> usize { u16::from_le_bytes(b.try_into().unwrap()) as usize }
fn le32(b: &[u8]) -> usize { u32::from_le_bytes(b.try_into().unwrap()) as usize }
fn i32le(b: &[u8]) -> i32 { i32::from_le_bytes(b.try_into().unwrap()) }

fn checked_pixels(width: usize, height: usize) -> Result<usize, ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError::Parse("zero-sized image".into()));
    }
    if width > MAX_DIM || height > MAX_DIM {
        return Err(ImageError::Unsupported("image dimensions too large".into()));
    }
    let pixels = width.checked_mul(height)
        .ok_or_else(|| ImageError::Unsupported("image dimensions overflow".into()))?;
    if pixels > MAX_PIXELS {
        return Err(ImageError::Unsupported("image has too many pixels".into()));
    }
    Ok(pixels)
}

/// Paeth predictor: pick the neighbour closest to `a + b - c`, with the
/// specified left/up/up-left tie order.
#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
}

#[inline]
fn defilter_byte(filter: u8, x: u8, a: u8, b: u8, c: u8) -> Result<u8, ImageError> {
    let pred = match filter {
        0 => 0,
        1 => a,
        2 => b,
        3 => ((a as u16 + b as u16) / 2) as u8,
        4 => paeth(a, b, c),
        _ => return Err(ImageError::Parse("bad PNG filter".into())),
    };
    Ok(x.wrapping_add(pred))
}

pub fn decode_png(data: &[u8]) -> Result<Image, ImageError> {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") { return Err(ImageError::Parse("bad PNG signature".into())); }
    let mut pos = 8usize;
    let mut header: Option<(usize, usize, u8, u8)> = None; // (width, height, depth, color)
    let mut palette: Vec<u8> = Vec::new();
    let mut transparency: Vec<u8> = Vec::new();
    let mut saw_trns = false;
    let mut idat: Vec<u8> = Vec::new();
    let mut saw_iend = false;

    while pos < data.len() {
        let head = pos.checked_add(8).ok_or_else(|| ImageError::Parse("chunk header overflow".into()))?;
        if head > data.len() { return Err(ImageError::Parse("truncated chunk header".into())); }
        let len = be32(&data[pos..pos + 4]);
        // pos + 12 + len must not overflow and must fit inside the file.
        let end = head.checked_add(len).and_then(|e| e.checked_add(4))
            .ok_or_else(|| ImageError::Parse("chunk length overflow".into()))?;
        if end > data.len() { return Err(ImageError::Parse("truncated chunk".into())); }
        let typ = &data[pos + 4..pos + 8];
        let body = &data[pos + 8..head + len];
        let want = compress::crc32(&data[pos + 4..head + len]);
        let got = u32::from_be_bytes(data[head + len..end].try_into().unwrap());
        if want != got { return Err(ImageError::Checksum); }

        match typ {
            b"IHDR" => {
                if header.is_some() { return Err(ImageError::Parse("duplicate IHDR".into())); }
                if len != 13 { return Err(ImageError::Parse("bad IHDR length".into())); }
                let width = be32(&body[..4]);
                let height = be32(&body[4..8]);
                let depth = body[8];
                let color = body[9];
                let compression = body[10];
                let filter_method = body[11];
                let interlace = body[12];
                if compression != 0 || filter_method != 0 {
                    return Err(ImageError::Unsupported("PNG compression/filter method".into()));
                }
                if depth != 8 || interlace != 0 || !matches!(color, 0 | 2 | 3 | 4 | 6) {
                    return Err(ImageError::Unsupported("PNG: need non-interlaced 8-bit".into()));
                }
                header = Some((width, height, depth, color));
            }
            b"PLTE" => {
                if !palette.is_empty() { return Err(ImageError::Parse("duplicate PLTE".into())); }
                if len == 0 || len % 3 != 0 || len > 256 * 3 {
                    return Err(ImageError::Parse("bad PLTE length".into()));
                }
                palette.extend_from_slice(body);
            }
            b"tRNS" => {
                if saw_trns { return Err(ImageError::Parse("duplicate tRNS".into())); }
                saw_trns = true;
                transparency.extend_from_slice(body);
            }
            b"IDAT" => {
                if idat.len().checked_add(len).is_none() {
                    return Err(ImageError::Parse("IDAT too large".into()));
                }
                idat.extend_from_slice(body);
            }
            b"IEND" => {
                if len != 0 { return Err(ImageError::Parse("bad IEND length".into())); }
                saw_iend = true;
                break;
            }
            _ => {
                // Unknown critical chunks must not be skipped (PNG spec).
                if typ[0] & 0x20 == 0 {
                    return Err(ImageError::Unsupported("unknown critical PNG chunk".into()));
                }
            }
        }
        pos = end;
    }

    let (width, height, depth, color) = header.ok_or_else(|| ImageError::Parse("missing IHDR".into()))?;
    if !saw_iend { return Err(ImageError::Parse("missing IEND".into())); }
    if idat.is_empty() { return Err(ImageError::Parse("missing IDAT".into())); }
    let _ = depth; // validated above; only 8-bit is supported.

    if color == 3 && palette.is_empty() { return Err(ImageError::Parse("indexed PNG without palette".into())); }
    match color {
        0 | 4 => {
            if saw_trns && (transparency.len() != 2 || transparency[0] != 0) {
                return Err(ImageError::Parse("bad grayscale tRNS".into()));
            }
        }
        2 => {
            if saw_trns && (transparency.len() != 6
                || transparency[0] != 0 || transparency[2] != 0 || transparency[4] != 0) {
                return Err(ImageError::Parse("bad truecolour tRNS".into()));
            }
        }
        3 => {
            if transparency.len() > palette.len() / 3 {
                return Err(ImageError::Parse("bad palette tRNS".into()));
            }
        }
        6 => {
            if !transparency.is_empty() { return Err(ImageError::Unsupported("tRNS with alpha channel".into())); }
        }
        _ => unreachable!(),
    }

    let channels = match color { 0 => 1, 2 => 3, 3 => 1, 4 => 2, 6 => 4, _ => unreachable!() };
    checked_pixels(width, height)?;
    let stride = width.checked_mul(channels)
        .ok_or_else(|| ImageError::Unsupported("PNG row too wide".into()))?;
    let raw = compress::unzlib(&idat).map_err(|_| ImageError::Parse("inflate failed".into()))?;
    let needed = (stride.checked_add(1).ok_or_else(|| ImageError::Parse("PNG stride overflow".into()))?)
        .checked_mul(height).ok_or_else(|| ImageError::Parse("PNG data size overflow".into()))?;
    if raw.len() < needed { return Err(ImageError::Parse("short image data".into())); }

    let mut out = Image::new(width, height);
    let mut prev = vec![0u8; stride];
    let mut row = vec![0u8; stride];
    for y in 0..height {
        let base = y * (stride + 1);
        let filter = raw[base];
        row.copy_from_slice(&raw[base + 1..base + 1 + stride]);
        for i in 0..stride {
            let a = if i >= channels { row[i - channels] } else { 0 };
            let b = prev[i];
            let c = if i >= channels { prev[i - channels] } else { 0 };
            row[i] = defilter_byte(filter, row[i], a, b, c)?;
        }

        let dst = &mut out.data[y * width * 4..(y + 1) * width * 4];
        for x in 0..width {
            let i = x * channels;
            let px = match color {
                0 => {
                    let g = row[i];
                    let alpha = if transparency.len() == 2 && g == transparency[1] { 0 } else { 255 };
                    [g, g, g, alpha]
                }
                2 => {
                    let alpha = if transparency.len() == 6
                        && row[i] == transparency[1]
                        && row[i + 1] == transparency[3]
                        && row[i + 2] == transparency[5] { 0 } else { 255 };
                    [row[i], row[i + 1], row[i + 2], alpha]
                }
                3 => {
                    let idx = row[i] as usize;
                    let p = idx * 3;
                    if p + 2 >= palette.len() { [0, 0, 0, 255] }
                    else {
                        [palette[p], palette[p + 1], palette[p + 2],
                         transparency.get(idx).copied().unwrap_or(255)]
                    }
                }
                4 => { let g = row[i]; [g, g, g, row[i + 1]] }
                6 => [row[i], row[i + 1], row[i + 2], row[i + 3]],
                _ => unreachable!(),
            };
            let j = x * 4;
            dst[j..j + 4].copy_from_slice(&px);
        }
        prev.copy_from_slice(&row);
    }
    Ok(out)
}

pub fn decode_bmp(data: &[u8]) -> Result<Image, ImageError> {
    if data.len() < 54 || &data[..2] != b"BM" { return Err(ImageError::Parse("short BMP".into())); }
    let offset = le32(&data[10..14]);
    let dib = le32(&data[14..18]);
    if dib < 40 { return Err(ImageError::Unsupported("BMP DIB header".into())); }
    let dib_end = 14usize.checked_add(dib)
        .ok_or_else(|| ImageError::Parse("BMP header overflow".into()))?;
    if data.len() < dib_end { return Err(ImageError::Parse("truncated BMP header".into())); }

    let w = le32(&data[18..22]);
    let hs = i32le(&data[22..26]);
    if hs == 0 { return Err(ImageError::Parse("zero-height BMP".into())); }
    let h = hs.unsigned_abs() as usize;
    let top_down = hs < 0;
    let bpp = le16(&data[28..30]);
    let compression = le32(&data[30..34]);
    let colors_used = if dib >= 40 { le32(&data[46..50]) } else { 0 };
    if compression != 0 && !(bpp == 32 && compression == 3) {
        return Err(ImageError::Unsupported("BMP compression".into()));
    }
    if !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
        return Err(ImageError::Unsupported("BMP bit depth".into()));
    }
    checked_pixels(w, h)?;

    let row_bytes = match bpp {
        1 => w.checked_add(7).ok_or_else(|| ImageError::Parse("BMP row overflow".into()))? / 8,
        4 => w.checked_add(1).ok_or_else(|| ImageError::Parse("BMP row overflow".into()))? / 2,
        8 => w,
        24 => w.checked_mul(3).ok_or_else(|| ImageError::Parse("BMP row overflow".into()))?,
        32 => w.checked_mul(4).ok_or_else(|| ImageError::Parse("BMP row overflow".into()))?,
        _ => unreachable!(),
    };
    let stride = row_bytes.checked_add(3)
        .ok_or_else(|| ImageError::Parse("BMP stride overflow".into()))? & !3;
    let needed = stride.checked_mul(h)
        .ok_or_else(|| ImageError::Parse("BMP data size overflow".into()))?;
    let end = offset.checked_add(needed)
        .ok_or_else(|| ImageError::Parse("BMP offset overflow".into()))?;
    if end > data.len() { return Err(ImageError::Parse("truncated BMP".into())); }

    let palette: Vec<[u8; 4]> = if bpp <= 8 {
        let count = if colors_used == 0 { 1usize << bpp } else { colors_used };
        let max = (data.len() - dib_end) / 4;
        if count > max || count > (1usize << bpp) {
            return Err(ImageError::Parse("truncated BMP palette".into()));
        }
        (0..count).map(|i| {
            let p = dib_end + i * 4;
            // The fourth palette byte is reserved; BMP readers treat it as opaque.
            [data[p + 2], data[p + 1], data[p + 0], if data[p + 3] == 0 { 255 } else { data[p + 3] }]
        }).collect()
    } else { Vec::new() };

    let mut img = Image::new(w, h);
    for y in 0..h {
        let sy = if top_down { y } else { h - 1 - y };
        let row_start = offset + sy * stride;
        let dst = &mut img.data[y * w * 4..(y + 1) * w * 4];
        match bpp {
            1 | 4 | 8 => {
                for x in 0..w {
                    let idx = match bpp {
                        8 => data[row_start + x] as usize,
                        4 => {
                            let byte = data[row_start + x / 2];
                            if x % 2 == 0 { (byte >> 4) as usize } else { (byte & 0x0f) as usize }
                        }
                        _ => {
                            let byte = data[row_start + x / 8];
                            ((byte >> (7 - x % 8)) & 1) as usize
                        }
                    };
                    let p = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                    dst[x * 4..x * 4 + 4].copy_from_slice(&p);
                }
            }
            24 => {
                for x in 0..w {
                    let i = row_start + x * 3;
                    let j = x * 4;
                    dst[j] = data[i + 2];
                    dst[j + 1] = data[i + 1];
                    dst[j + 2] = data[i];
                    dst[j + 3] = 255;
                }
            }
            32 => {
                for x in 0..w {
                    let i = row_start + x * 4;
                    let j = x * 4;
                    dst[j] = data[i + 2];
                    dst[j + 1] = data[i + 1];
                    dst[j + 2] = data[i];
                    dst[j + 3] = data[i + 3];
                }
            }
            _ => unreachable!(),
        }
    }
    Ok(img)
}

/// Write one scanline with the chosen PNG filter. The filter operates on the
/// original (unfiltered) source bytes; `prev` is the previous original row.
fn filter_row(src: &[u8], prev: &[u8], bpp: usize, filter: u8, out: &mut [u8]) -> u64 {
    let mut score = 0u64;
    for i in 0..src.len() {
        let a = if i >= bpp { src[i - bpp] } else { 0 };
        let b = if prev.is_empty() { 0 } else { prev[i] };
        let c = if prev.is_empty() || i < bpp { 0 } else { prev[i - bpp] };
        let pred = match filter {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((a as u16 + b as u16) / 2) as u8,
            4 => paeth(a, b, c),
            _ => unreachable!(),
        };
        let v = src[i].wrapping_sub(pred);
        out[i] = v;
        score += (v as i8 as i16).unsigned_abs() as u64;
    }
    score
}

pub fn encode_png(img: &Image) -> Vec<u8> {
    if checked_pixels(img.width, img.height).is_err() { return Vec::new(); }
    let stride = match img.width.checked_mul(4) { Some(s) => s, None => return Vec::new() };
    let total = match stride.checked_mul(img.height) { Some(s) => s, None => return Vec::new() };
    if img.data.len() < total { return Vec::new(); }

    let mut raw = Vec::with_capacity((stride + 1) * img.height);
    let mut scratch = vec![0u8; stride];
    for y in 0..img.height {
        let src = &img.data[y * stride..(y + 1) * stride];
        let prev = if y == 0 { &[][..] } else { &img.data[(y - 1) * stride..y * stride] };
        let mut best = (u64::MAX, 0u8);
        let mut last_written = 0xFFu8;
        for filter in 0..=4u8 {
            let score = filter_row(src, prev, 4, filter, &mut scratch);
            last_written = filter;
            if score < best.0 { best = (score, filter); }
        }
        // The loop leaves `scratch` holding filter 4; rewrite it when a
        // different filter scored best, otherwise the filter byte and the
        // filtered bytes disagree and every later row decodes to garbage.
        if last_written != best.1 { filter_row(src, prev, 4, best.1, &mut scratch); }
        raw.push(best.1);
        raw.extend_from_slice(&scratch);
    }

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(img.width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(img.height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &compress::zlib_compress(&raw));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, typ: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    // Type and body are contiguous, so CRC them in place instead of building
    // another temporary buffer.
    let crc_start = out.len();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    let crc = compress::crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_roundtrip() {
        let mut img = Image::new(3, 2);
        img.set(0, 0, [255, 0, 0, 255]);
        img.set(2, 1, [0, 0, 255, 128]);
        let bytes = encode_png(&img);
        let back = decode_png(&bytes).unwrap();
        assert_eq!(back.width, 3);
        assert_eq!(back.get(0, 0), [255, 0, 0, 255]);
        assert_eq!(back.get(2, 1), [0, 0, 255, 128]);
    }
    #[test]
    fn jpeg_baseline_fixture() {
        let data = include_bytes!("../tests/data/test.jpg");
        let img = decode(data).unwrap();
        assert_eq!((img.width, img.height), (4, 4));
        let mut distinct = img.data.chunks_exact(4)
            .map(|p| [p[0], p[1], p[2]])
            .collect::<Vec<_>>();
        distinct.sort();
        distinct.dedup();
        assert!(!distinct.is_empty());
        assert!(distinct.iter().any(|p| p.iter().any(|c| *c != 0)),
            "JPEG fixture decoded to all black");
    }

    #[test]
    fn jpeg_subsampled_fixture() {
        let data = include_bytes!("../tests/data/big.jpg");
        let img = decode(data).unwrap();
        assert_eq!((img.width, img.height), (32, 24));
        let mut colors = std::collections::HashSet::new();
        for y in 0..img.height {
            for x in 0..img.width {
                colors.insert(img.get(x, y));
            }
        }
        assert!(colors.len() > 32, "JPEG detail lost: {} colors", colors.len());
        assert!(img.get(0, 0)[0] < 80 && img.get(31, 23)[0] > 100,
            "unexpected JPEG gradient endpoints");
    }

    #[test]
    fn gif_fixture() {
        let data = include_bytes!("../tests/data/test.gif");
        let img = decode(data).unwrap();
        assert_eq!((img.width, img.height), (4, 4));
        let opaque = img.data.chunks_exact(4).filter(|p| p[3] != 0).count();
        assert!(opaque > 0, "GIF fixture produced no opaque pixels");
    }

    #[test]
    fn gif_interlaced_multi_frame_fixture() {
        let data = include_bytes!("../tests/data/anim.gif");
        let img = decode(data).unwrap();
        assert_eq!((img.width, img.height), (24, 16));
        let colors = img.data.chunks_exact(4)
            .filter(|p| p[3] != 0)
            .map(|p| [p[0], p[1], p[2]])
            .collect::<std::collections::HashSet<_>>();
        assert!(colors.len() >= 2, "interlaced GIF lost palette variety");
    }

    #[test]
    fn webp_is_unsupported_without_deps() {
        let data = include_bytes!("../tests/data/test.webp");
        assert!(matches!(decode(data), Err(ImageError::Unsupported(_))));
    }

    #[test]
    fn png_filters() {
        let mut img = Image::new(8, 4);
        for y in 0..4 { for x in 0..8 { img.set(x, y, [(x * 30) as u8, (y * 60) as u8, 77, 255]); } }
        let back = decode_png(&encode_png(&img)).unwrap();
        assert_eq!(back.get(5, 2), img.get(5, 2));
    }
}
