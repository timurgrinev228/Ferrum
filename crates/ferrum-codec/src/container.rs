//! Dependency-free container inspection: codec tags, dimensions, cover art.
//!
//! This gives the browser useful metadata (and often a poster) before any
//! external decoder is spawned. All scans are bounded and overflow-checked.

use crate::{CodecError, Video};
use ferrum_image::{Image, decode as decode_image};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Av1,
    Vp8,
    Vp9,
    Mjpeg,
    Mpeg4,
    Unknown,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Av1 => "av1",
            Self::Vp8 => "vp8",
            Self::Vp9 => "vp9",
            Self::Mjpeg => "mjpeg",
            Self::Mpeg4 => "mpeg4",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VideoInfo {
    pub codec: VideoCodec,
    pub width: usize,
    pub height: usize,
}

fn codec_from_tag(tag: &[u8; 4]) -> VideoCodec {
    match tag {
        b"avc1" | b"avc3" | b"h264" => VideoCodec::H264,
        b"av01" => VideoCodec::Av1,
        b"vp08" | b"vp8 " => VideoCodec::Vp8,
        b"vp09" => VideoCodec::Vp9,
        b"mp4v" => VideoCodec::Mpeg4,
        b"mjpa" | b"mjpb" => VideoCodec::Mjpeg,
        _ => VideoCodec::Unknown,
    }
}

fn be32(b: &[u8]) -> usize { u32::from_be_bytes(b.try_into().unwrap()) as usize }

/// Walk ISO BMFF boxes; `visit` receives (fourcc, body range).
fn mp4_boxes<F: FnMut(&[u8; 4], usize, usize)>(data: &[u8], start: usize, end: usize, depth: u8, visit: &mut F) {
    if depth > 8 { return; }
    let mut pos = start;
    while pos + 8 <= end {
        let size = be32(&data[pos..pos + 4]);
        let header = if size == 1 {
            if pos + 16 > end { return; }
            let large = u64::from_be_bytes(data[pos + 8..pos + 16].try_into().unwrap());
            if large > usize::MAX as u64 { return; }
            (large as usize, 16)
        } else if size == 0 {
            (end.saturating_sub(pos), 8)
        } else {
            (size, 8)
        };
        if header.0 < header.1 || pos.checked_add(header.0).map_or(true, |n| n > end) { return; }
        let mut typ = [0u8; 4];
        typ.copy_from_slice(&data[pos + 4..pos + 8]);
        let body_start = pos + header.1;
        let body_end = pos + header.0;
        visit(&typ, body_start, body_end);
        if matches!(&typ, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"stsd" | b"meta" | b"ilst" | b"udta" | b"dinf") {
            let skip = if typ == *b"meta" { 4 } else { 0 };
            mp4_boxes(data, body_start + skip.min(body_end - body_start), body_end, depth + 1, visit);
        }
        pos += header.0;
    }
}

pub fn mp4_info(data: &[u8]) -> Option<VideoInfo> {
    let mut found: Option<VideoInfo> = None;
    let mut visit = |typ: &[u8; 4], body: usize, end: usize| {
        if found.is_some() || typ != b"stsd" || body + 8 > end { return; }
        let count = be32(&data[body + 4..body + 8]);
        if count == 0 { return; }
        let mut pos = body + 8;
        for _ in 0..count.min(16) {
            if pos + 8 > end { return; }
            let size = be32(&data[pos..pos + 4]);
            if size < 8 || pos + size > end { return; }
            let mut fourcc = [0u8; 4];
            fourcc.copy_from_slice(&data[pos + 4..pos + 8]);
            let codec = codec_from_tag(&fourcc);
            if codec != VideoCodec::Unknown && pos + 36 <= end {
                let width = u16::from_be_bytes([data[pos + 32], data[pos + 33]]) as usize;
                let height = u16::from_be_bytes([data[pos + 34], data[pos + 35]]) as usize;
                found = Some(VideoInfo { codec, width, height });
                return;
            }
            pos += size;
        }
    };
    mp4_boxes(data, 0, data.len(), 0, &mut visit);
    found
}

/// Locate embedded cover art (`moov/udta/meta/ilst/covr`) without decoding
/// the video stream. Works for MP4/M4A files carrying an attached picture.
pub fn cover_art(data: &[u8]) -> Option<&[u8]> {
    let mut result: Option<&[u8]> = None;
    let mut visit = |typ: &[u8; 4], body: usize, end: usize| {
        if result.is_some() || typ != b"covr" { return; }
        let mut pos = body;
        while pos + 8 <= end {
            let size = be32(&data[pos..pos + 4]);
            if size < 8 || pos + size > end { return; }
            let mut fourcc = [0u8; 4];
            fourcc.copy_from_slice(&data[pos + 4..pos + 8]);
            if &fourcc == b"data" && pos + size > body + 12 {
                let payload = &data[pos + 16..pos + size];
                if payload.len() > 8 { result = Some(payload); return; }
            }
            pos += size;
        }
    };
    mp4_boxes(data, 0, data.len(), 0, &mut visit);
    result
}

/// EBML/WebM codec and dimension scan. IDs are searched directly instead of
/// building a full EBML tree; the values are checked for sane ranges.
pub fn webm_info(data: &[u8]) -> Option<VideoInfo> {
    let tag = |needle: &[u8]| -> Option<VideoCodec> {
        if find_bytes(data, needle).is_some() {
            Some(match needle {
                b"V_VP8" => VideoCodec::Vp8,
                b"V_VP9" => VideoCodec::Vp9,
                b"V_AV1" => VideoCodec::Av1,
                b"V_MJPEG" => VideoCodec::Mjpeg,
                _ => VideoCodec::Unknown,
            })
        } else { None }
    };
    let codec = tag(b"V_AV1").or_else(|| tag(b"V_VP9")).or_else(|| tag(b"V_VP8"))
        .or_else(|| tag(b"V_MJPEG"))?;
    let ebml_uint = |id: u8| -> Option<usize> {
        let mut pos = 0;
        while pos + 3 < data.len() {
            if data[pos] == id {
                let size = data[pos + 1] & 0x7f;
                if size == 0 || size > 4 || pos + 2 + size as usize > data.len() { return None; }
                let mut value = 0usize;
                for &b in &data[pos + 2..pos + 2 + size as usize] { value = (value << 8) | b as usize; }
                if value > 0 && value <= 0x1_0000 { return Some(value); }
            }
            pos += 1;
        }
        None
    };
    Some(VideoInfo {
        codec,
        width: ebml_uint(0xb0).unwrap_or(0),
        height: ebml_uint(0xba).unwrap_or(0),
    })
}

pub fn video_info(data: &[u8]) -> Option<VideoInfo> {
    if data.len() > 12 && &data[4..8] == b"ftyp" { mp4_info(data) }
    else if data.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) { webm_info(data) }
    else { None }
}

/// OpusHead fields from an Ogg Opus stream.
#[derive(Clone, Copy, Debug)]
pub struct OpusInfo {
    pub channels: u16,
    pub sample_rate: u32,
    pub pre_skip: u16,
}

pub fn opus_info(data: &[u8]) -> Option<OpusInfo> {
    let at = find_bytes(data, b"OpusHead")?;
    if at + 19 > data.len() { return None; }
    let channels = data[at + 9] as u16;
    let pre_skip = u16::from_le_bytes([data[at + 10], data[at + 11]]);
    let rate = u32::from_le_bytes(data[at + 12..at + 16].try_into().ok()?);
    if channels == 0 || channels > 32 { return None; }
    Some(OpusInfo { channels, sample_rate: if rate == 0 { 48_000 } else { rate }, pre_skip })
}

pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() { return None; }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Build a one-frame video from native cover art, if the container has it.
pub fn native_poster(data: &[u8]) -> Option<Result<Video, CodecError>> {
    let art = cover_art(data)?;
    match decode_image(art) {
        Ok(img) => Some(Ok(Video { width: img.width, height: img.height, frames: vec![img] })),
        Err(e) => Some(Err(CodecError::Decode(format!("cover art: {e}")))),
    }
}

/// Extract a still image from a Motion-JPEG MP4 sample entry, if present.
pub fn mjpeg_poster(data: &[u8]) -> Option<Result<Image, CodecError>> {
    let info = mp4_info(data)?;
    if info.codec != VideoCodec::Mjpeg { return None; }
    let at = find_bytes(data, &[0xff, 0xd8, 0xff])?;
    let mut end = at;
    while end + 1 < data.len() && !(data[end] == 0xff && data[end + 1] == 0xd9) { end += 1; }
    if end + 2 > data.len() { return None; }
    Some(decode_image(&data[at..end + 2]).map_err(|e| CodecError::Decode(e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opus_head() {
        let mut data = b"OggS".to_vec();
        data.extend_from_slice(b"OpusHead");
        data.extend_from_slice(&[1, 2]);
        data.extend_from_slice(&312u16.to_le_bytes());
        data.extend_from_slice(&48_000u32.to_le_bytes());
        data.extend_from_slice(&[0, 0, 0]);
        let info = opus_info(&data).unwrap();
        assert_eq!((info.channels, info.sample_rate, info.pre_skip), (2, 48_000, 312));
    }
}
