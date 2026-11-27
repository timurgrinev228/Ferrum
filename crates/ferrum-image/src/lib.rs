//! PNG/BMP image codecs and a simple RGBA buffer, implemented from scratch.

use ferrum_compress as compress;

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

pub fn decode_jpeg(data: &[u8]) -> Result<Image, ImageError> {
    use std::io::Cursor;
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(data));
    decoder.read_info().map_err(|e| ImageError::Parse(format!("JPEG header: {e}")))?;
    let info = decoder.info().ok_or_else(|| ImageError::Parse("JPEG info missing".into()))?;
    let raw = decoder.decode().map_err(|e| ImageError::Parse(format!("JPEG decode: {e}")))?;
    if info.width as usize * info.height as usize > 4_000_000 { return Err(ImageError::Parse("JPEG too large".into())); }
    let mut img = Image::new(info.width as usize, info.height as usize);
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            for i in 0..info.width as usize * info.height as usize {
                let p = i * 3;
                img.data[i * 4..i * 4 + 4].copy_from_slice(&[raw[p], raw[p + 1], raw[p + 2], 255]);
            }
        }
        jpeg_decoder::PixelFormat::L8 => {
            for i in 0..info.width as usize * info.height as usize {
                let g = raw[i];
                img.data[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
        jpeg_decoder::PixelFormat::L16 => {
            for i in 0..info.width as usize * info.height as usize {
                let g = raw[i * 2 + 1];
                img.data[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            for i in 0..info.width as usize * info.height as usize {
                let p = i * 4;
                let r = (255u16.saturating_sub(raw[p] as u16) * 255u16.saturating_sub(raw[p + 3] as u16) / 255) as u8;
                let g = (255u16.saturating_sub(raw[p + 1] as u16) * 255u16.saturating_sub(raw[p + 3] as u16) / 255) as u8;
                let b = (255u16.saturating_sub(raw[p + 2] as u16) * 255u16.saturating_sub(raw[p + 3] as u16) / 255) as u8;
                img.data[i * 4..i * 4 + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
    }
    Ok(img)
}

pub fn decode_gif(data: &[u8]) -> Result<Image, ImageError> {
    use std::io::Cursor;
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = opts.read_info(Cursor::new(data)).map_err(|e| ImageError::Parse(format!("GIF info: {e}")))?;
    if decoder.width() as usize * decoder.height() as usize > 4_000_000 { return Err(ImageError::Parse("GIF too large".into())); }
    let mut img = Image::new(decoder.width() as usize, decoder.height() as usize);
    while let Some(frame) = decoder.read_next_frame().map_err(|e| ImageError::Parse(format!("GIF frame: {e}")))? {
        for y in 0..frame.height as usize {
            for x in 0..frame.width as usize {
                let src = (y * frame.width as usize + x) * 4;
                let px = [frame.buffer[src], frame.buffer[src + 1], frame.buffer[src + 2], frame.buffer[src + 3]];
                if px[3] != 0 {
                    img.blend(frame.left as usize + x, frame.top as usize + y, px);
                }
            }
        }
    }
    Ok(img)
}

pub fn decode_webp(data: &[u8]) -> Result<Image, ImageError> {
    let decoder = webp::Decoder::new(data);
    let decoded = decoder.decode().ok_or_else(|| ImageError::Parse("WebP decode failed".into()))?;
    let has_alpha = webp::BitstreamFeatures::new(data).map(|f| f.has_alpha()).unwrap_or(false);
    let bytes: &[u8] = &decoded;
    if decoded.width() as usize * decoded.height() as usize > 4_000_000 { return Err(ImageError::Parse("WebP too large".into())); }
    let mut img = Image::new(decoded.width() as usize, decoded.height() as usize);
    if has_alpha {
        img.data.copy_from_slice(bytes);
    } else {
        for (i, px) in bytes.chunks_exact(3).enumerate() {
            img.data[i * 4..i * 4 + 4].copy_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    Ok(img)
}

fn be32(b: &[u8]) -> usize { u32::from_be_bytes(b.try_into().unwrap()) as usize }
fn le16(b: &[u8]) -> usize { u16::from_le_bytes(b.try_into().unwrap()) as usize }
fn le32(b: &[u8]) -> usize { u32::from_le_bytes(b.try_into().unwrap()) as usize }

pub fn decode_png(data: &[u8]) -> Result<Image, ImageError> {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") { return Err(ImageError::Parse("bad PNG signature".into())); }
    let mut pos = 8;
    let mut width = 0; let mut height = 0; let mut depth = 0; let mut color = 0; let mut interlace = 0;
    let mut palette: Vec<u8> = Vec::new();
    let mut transparency: Vec<u8> = Vec::new();
    let mut idat = Vec::new();
    while pos + 8 <= data.len() {
        let len = be32(&data[pos..pos + 4]);
        let typ = &data[pos + 4..pos + 8];
        if pos + 12 + len > data.len() { return Err(ImageError::Parse("truncated chunk".into())); }
        let body = &data[pos + 8..pos + 8 + len];
        let want = compress::crc32(&data[pos + 4..pos + 8 + len]);
        let got = u32::from_be_bytes(data[pos + 8 + len..pos + 12 + len].try_into().unwrap());
        if want != got { return Err(ImageError::Checksum); }
        match typ {
            b"IHDR" => {
                width = be32(&body[..4]); height = be32(&body[4..8]);
                depth = body[8]; color = body[9]; interlace = body[12];
            }
            b"PLTE" => palette.extend_from_slice(body),
            b"tRNS" => transparency.extend_from_slice(body),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    if width == 0 || height == 0 || interlace != 0 || depth != 8 {
        return Err(ImageError::Unsupported("PNG: need non-interlaced 8-bit".into()));
    }
    let channels = match color { 0 => 1, 2 => 3, 3 => 1, 4 => 2, 6 => 4, _ => return Err(ImageError::Unsupported("PNG color type".into())) };
    let raw = compress::unzlib(&idat).map_err(|_| ImageError::Parse("inflate failed".into()))?;
    let stride = width * channels;
    if raw.len() < (stride + 1) * height { return Err(ImageError::Parse("short image data".into())); }
    let mut out = Image::new(width, height);
    let mut prev = vec![0u8; stride];
    let mut row = vec![0u8; stride];
    for y in 0..height {
        let filter = raw[y * (stride + 1)];
        let src = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        row.copy_from_slice(&src[..stride]);
        for i in 0..stride {
            let a = if i >= channels { row[i - channels] } else { 0 };
            let b = prev[i];
            let c = if i >= channels { prev[i - channels] } else { 0 };
            row[i] = match filter {
                0 => row[i],
                1 => row[i].wrapping_add(a),
                2 => row[i].wrapping_add(b),
                3 => row[i].wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => {
                    let p = a as i32 + b as i32 - c as i32;
                    let pa = (p - a as i32).abs(); let pb = (p - b as i32).abs(); let pc = (p - c as i32).abs();
                    let pred = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
                    row[i].wrapping_add(pred)
                }
                _ => return Err(ImageError::Parse("bad filter".into())),
            };
        }
        for x in 0..width {
            let i = x * channels;
            let px = match color {
                0 => { let g = row[i]; [g, g, g, transparency.first().copied().unwrap_or(255)] }
                2 => [row[i], row[i + 1], row[i + 2], 255],
                3 => {
                    let idx = row[i] as usize * 3;
                    if idx + 2 >= palette.len() { [0, 0, 0, 255] }
                    else { [palette[idx], palette[idx + 1], palette[idx + 2], transparency.get(row[i] as usize).copied().unwrap_or(255)] }
                }
                4 => { let g = row[i]; [g, g, g, row[i + 1]] }
                6 => [row[i], row[i + 1], row[i + 2], row[i + 3]],
                _ => unreachable!(),
            };
            out.set(x, y, px);
        }
        prev.copy_from_slice(&row);
    }
    Ok(out)
}

pub fn decode_bmp(data: &[u8]) -> Result<Image, ImageError> {
    if data.len() < 54 { return Err(ImageError::Parse("short BMP".into())); }
    let offset = le32(&data[10..14]);
    let w = le32(&data[18..22]);
    let h = le32(&data[22..26]);
    let bpp = le16(&data[28..30]);
    if bpp != 24 && bpp != 32 { return Err(ImageError::Unsupported("BMP bit depth".into())); }
    let stride = ((w * (bpp / 8) + 3) / 4) * 4;
    if offset + stride * h > data.len() { return Err(ImageError::Parse("truncated BMP".into())); }
    let mut img = Image::new(w, h);
    for y in 0..h {
        let sy = h - 1 - y;
        for x in 0..w {
            let i = offset + sy * stride + x * (bpp / 8);
            let (b, g, r, a) = if bpp == 24 { (data[i], data[i + 1], data[i + 2], 255) } else { (data[i], data[i + 1], data[i + 2], data[i + 3]) };
            img.set(x, y, [r, g, b, a]);
        }
    }
    Ok(img)
}

pub fn encode_png(img: &Image) -> Vec<u8> {
    let mut raw = Vec::with_capacity((img.width * 4 + 1) * img.height);
    for y in 0..img.height {
        raw.push(0);
        for x in 0..img.width {
            let p = img.get(x, y);
            raw.extend_from_slice(&p);
        }
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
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
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    let mut crc_data = typ.to_vec();
    crc_data.extend_from_slice(body);
    out.extend_from_slice(&compress::crc32(&crc_data).to_be_bytes());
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
    fn png_filters() {
        let mut img = Image::new(8, 4);
        for y in 0..4 { for x in 0..8 { img.set(x, y, [(x * 30) as u8, (y * 60) as u8, 77, 255]); } }
        let back = decode_png(&encode_png(&img)).unwrap();
        assert_eq!(back.get(5, 2), img.get(5, 2));
    }
}
