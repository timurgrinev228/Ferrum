//! ICC profiles, EXIF orientation, and PNG/WebP metadata extraction.
//!
//! Metadata is parsed without touching the pixel decoder: callers can decode
//! pixels once and then apply orientation if the file asks for it.

use crate::{Image, ImageError};
use ferrum_compress as compress;

const MAX_PROFILE: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Metadata {
    pub icc_profile: Option<Vec<u8>>,
    pub exif: Option<Vec<u8>>,
    /// EXIF Orientation tag (1..8), 1 when absent.
    pub orientation: u8,
    pub aspect: Option<(u32, u32)>,
}

impl Metadata {
    pub fn is_oriented(&self) -> bool { self.orientation >= 2 && self.orientation <= 8 }
}

/// Parse metadata from a supported image container. Unknown formats yield an
/// empty (but valid) metadata struct.
pub fn parse_metadata(data: &[u8]) -> Metadata {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") { parse_png(data) }
    else if data.starts_with(&[0xff, 0xd8]) { parse_jpeg(data) }
    else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" { parse_webp(data) }
    else { Metadata::default() }
}

/// Combine the ordered ICC_PROFILE fragments from JPEG APP2 segments.
fn append_icc(meta: &mut Metadata, payload: &[u8]) {
    if !payload.starts_with(b"ICC_PROFILE\0") || payload.len() < 14 { return; }
    let seq = payload[12] as usize;
    let mut profile = meta.icc_profile.take().unwrap_or_default();
    if seq == 1 { profile.clear(); }
    let room = MAX_PROFILE.saturating_sub(profile.len());
    if payload.len() - 14 <= room { profile.extend_from_slice(&payload[14..]); }
    meta.icc_profile = Some(profile);
}

fn parse_jpeg(data: &[u8]) -> Metadata {
    let mut meta = Metadata::default();
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        if data[pos] != 0xff { pos += 1; continue; }
        let marker = data[pos + 1];
        if marker == 0xd9 || marker == 0xda { break; }
        if marker == 0xff { pos += 1; continue; }
        let len = u16::from_be_bytes([data[pos + 2], data[pos + 3]]) as usize;
        if len < 2 || pos + 2 + len > data.len() { break; }
        let body = &data[pos + 4..pos + 2 + len];
        match marker {
            0xe0 => {
                // JFIF density: 1 = dots per inch, 2 = dots per cm.
                if body.len() >= 11 && body.starts_with(b"JFIF\0") {
                    let x = u16::from_be_bytes([body[8], body[9]]) as u32;
                    let y = u16::from_be_bytes([body[10], body[11..].first().copied().unwrap_or(0)]) as u32;
                    if x > 0 && y > 0 { meta.aspect = Some((x, y)); }
                }
            }
            0xe1 => {
                if body.starts_with(b"Exif\0\0") {
                    let tiff = &body[6..];
                    meta.exif = Some(tiff.to_vec());
                    meta.orientation = orientation_from_tiff(tiff).unwrap_or(1);
                }
            }
            0xe2 => append_icc(&mut meta, body),
            _ => {}
        }
        pos += 2 + len;
    }
    meta
}

fn parse_png(data: &[u8]) -> Metadata {
    let mut meta = Metadata::default();
    let mut pos = 8usize;
    while pos + 8 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        if pos + 12 + len > data.len() { break; }
        let typ = &data[pos + 4..pos + 8];
        let body = &data[pos + 8..pos + 8 + len];
        match typ {
            b"iCCP" => {
                if let Some(zero) = body.iter().position(|&b| b == 0) {
                    if zero + 2 <= body.len() && body[zero + 1] == 0 {
                        if let Ok(profile) = compress::unzlib_limited(&body[zero + 2..], MAX_PROFILE) {
                            meta.icc_profile = Some(profile);
                        }
                    }
                }
            }
            b"eXIf" => {
                meta.exif = Some(body.to_vec());
                meta.orientation = orientation_from_tiff(body).unwrap_or(1);
            }
            b"pHYs" => {
                if body.len() >= 9 {
                    let x = u32::from_be_bytes(body[..4].try_into().unwrap());
                    let y = u32::from_be_bytes(body[4..8].try_into().unwrap());
                    if x > 0 && y > 0 { meta.aspect = Some((x, y)); }
                }
            }
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    meta
}

fn parse_webp(data: &[u8]) -> Metadata {
    let mut meta = Metadata::default();
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let fourcc = &data[pos..pos + 4];
        let len = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let end = pos + 8 + len + (len & 1);
        if end > data.len() { break; }
        let body = &data[pos + 8..pos + 8 + len];
        match fourcc {
            b"ICCP" => meta.icc_profile = Some(body.to_vec()),
            b"EXIF" => {
                meta.exif = Some(body.to_vec());
                meta.orientation = orientation_from_tiff(body).unwrap_or(1);
            }
            _ => {}
        }
        pos = end;
    }
    meta
}

/// Read EXIF Orientation from a TIFF header (II or MM byte order).
fn orientation_from_tiff(tiff: &[u8]) -> Option<u8> {
    if tiff.len() < 8 { return None; }
    let little = match &tiff[..2] { b"II" => true, b"MM" => false, _ => return None };
    let u16at = |at: usize| -> Option<u16> {
        let b = tiff.get(at..at + 2)?;
        Some(if little { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    };
    let u32at = |at: usize| -> Option<u32> {
        let b = tiff.get(at..at + 4)?;
        Some(if little { u32::from_le_bytes(b.try_into().ok()?) } else { u32::from_be_bytes(b.try_into().ok()?) })
    };
    if u16at(2)? != 42 { return None; }
    let ifd = u32at(4)? as usize;
    let count = u16at(ifd)? as usize;
    if count > 512 { return None; }
    for i in 0..count {
        let at = ifd.checked_add(2 + i * 12)?;
        if u16at(at)? == 0x0112 {
            let value = u16at(at + 8)?;
            return if (1..=8).contains(&value) { Some(value as u8) } else { None };
        }
    }
    None
}

/// Transform pixels according to EXIF Orientation. Rotations change the
/// dimensions; mirrors keep them.
pub fn apply_orientation(img: &Image, orientation: u8) -> Image {
    if !(1..=8).contains(&orientation) { return img.clone(); }
    let swap = orientation >= 5;
    let (w, h) = if swap { (img.height, img.width) } else { (img.width, img.height) };
    let mut out = Image::new(w, h);
    for y in 0..img.height {
        for x in 0..img.width {
            let (dx, dy) = match orientation {
                1 => (x, y),
                2 => (img.width - 1 - x, y),
                3 => (img.width - 1 - x, img.height - 1 - y),
                4 => (x, img.height - 1 - y),
                5 => (y, x),
                6 => (img.height - 1 - y, x),
                7 => (img.width - 1 - y, img.height - 1 - x),
                8 => (y, img.width - 1 - x),
                _ => unreachable!(),
            };
            out.set(dx, dy, img.get(x, y));
        }
    }
    out
}

/// Decode pixels and apply EXIF orientation in one step.
pub fn decode_oriented(data: &[u8]) -> Result<Image, ImageError> {
    let img = crate::decode(data)?;
    let meta = parse_metadata(data);
    if meta.is_oriented() { Ok(apply_orientation(&img, meta.orientation)) } else { Ok(img) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orientation_matrices() {
        let mut img = Image::new(2, 3);
        for y in 0..3 { for x in 0..2 { img.set(x, y, [(x * 10 + y) as u8, 0, 0, 255]); } }
        let rot = apply_orientation(&img, 6);
        assert_eq!((rot.width, rot.height), (3, 2));
        assert_eq!(rot.get(2, 0), img.get(0, 0));
        let back = apply_orientation(&rot, 8);
        assert_eq!(back.data, img.data);
        let flip = apply_orientation(&img, 2);
        assert_eq!(flip.get(1, 0), img.get(0, 0));
    }

    #[test]
    fn tiff_orientation_read() {
        // Minimal TIFF: II, 42, IFD at 8, one SHORT entry = 6.
        let tiff = [
            b'I', b'I', 42, 0, 8, 0, 0, 0,
            1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0,
            0, 0, 0, 0,
        ];
        assert_eq!(orientation_from_tiff(&tiff), Some(6));
    }
}
