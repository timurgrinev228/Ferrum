//! Animated PNG (APNG) decoder: acTL/fcTL/fdAT, frame compositing, disposal.
//!
//! APNG sub-frames are ordinary PNG IDAT streams with their own IHDR
//! dimensions. Each one is decoded through the regular PNG path and then
//! composited onto the canvas with the frame's blend/dispose operations.

use crate::{Image, ImageError, decode_png};
use ferrum_compress as compress;

const MAX_FRAMES: usize = 4096;

#[derive(Clone, Debug)]
pub struct AnimationFrame {
    pub image: Image,
    pub delay_ms: u32,
    pub dispose_op: u8,
    pub blend_op: u8,
}

#[derive(Clone, Debug)]
pub struct Animation {
    pub width: usize,
    pub height: usize,
    pub loop_count: u16,
    pub frames: Vec<AnimationFrame>,
}

#[derive(Clone, Copy)]
struct Actl { frames: usize, plays: u16 }

#[derive(Clone, Copy)]
struct Fctl {
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    delay_ms: u32,
    dispose_op: u8,
    blend_op: u8,
}

fn be32(b: &[u8]) -> usize { u32::from_be_bytes(b.try_into().unwrap()) as usize }

fn dispose(canvas: &mut Image, prev: &Fctl, saved: &Option<Image>) {
    match prev.dispose_op {
        1 => {
            let x_end = prev.x.saturating_add(prev.width).min(canvas.width);
            let y_end = prev.y.saturating_add(prev.height).min(canvas.height);
            for y in prev.y.min(canvas.height)..y_end {
                let start = (y * canvas.width + prev.x.min(canvas.width)) * 4;
                let end = (y * canvas.width + x_end) * 4;
                if start <= end && end <= canvas.data.len() { canvas.data[start..end].fill(0); }
            }
        }
        2 => {
            if let Some(before) = saved {
                if before.data.len() == canvas.data.len() { canvas.data.copy_from_slice(&before.data); }
            }
        }
        _ => {}
    }
}

fn blend(canvas: &mut Image, frame: &Image, f: &Fctl) -> Result<(), ImageError> {
    if f.x.checked_add(f.width).map_or(true, |n| n > canvas.width)
        || f.y.checked_add(f.height).map_or(true, |n| n > canvas.height)
    {
        return Err(ImageError::Parse("APNG frame outside canvas".into()));
    }
    for y in 0..f.height {
        for x in 0..f.width {
            let src = frame.get(x, y);
            if f.blend_op == 0 || src[3] == 255 {
                canvas.set(f.x + x, f.y + y, src);
            } else if src[3] != 0 {
                let dst = canvas.get(f.x + x, f.y + y);
                let a = src[3] as u16;
                let mix = |s: u8, d: u8| -> u8 {
                    ((s as u16 * a + d as u16 * (255 - a)) / 255) as u8
                };
                canvas.set(f.x + x, f.y + y, [
                    mix(src[0], dst[0]), mix(src[1], dst[1]), mix(src[2], dst[2]),
                    (a + dst[3] as u16 * (255 - a) / 255) as u8,
                ]);
            }
        }
    }
    Ok(())
}

fn png_chunk(out: &mut Vec<u8>, typ: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    let crc = compress::crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn decode_frame(ihdr: &[u8; 13], compressed: &[u8], f: &Fctl) -> Result<Image, ImageError> {
    if compressed.is_empty() { return Err(ImageError::Parse("APNG frame has no image data".into())); }
    let mut head = *ihdr;
    head[..4].copy_from_slice(&(f.width as u32).to_be_bytes());
    head[4..8].copy_from_slice(&(f.height as u32).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png_chunk(&mut png, b"IHDR", &head);
    png_chunk(&mut png, b"IDAT", compressed);
    png_chunk(&mut png, b"IEND", &[]);
    decode_png(&png)
}

pub fn decode_animation(data: &[u8]) -> Result<Animation, ImageError> {
    if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(ImageError::Parse("bad PNG signature".into()));
    }
    let mut pos = 8usize;
    let mut ihdr: Option<[u8; 13]> = None;
    let mut actl: Option<Actl> = None;
    let mut default_idat: Vec<u8> = Vec::new();
    let mut frames: Vec<(Fctl, Vec<u8>)> = Vec::new();
    let mut pending: Option<Fctl> = None;
    let mut frame_idat: Vec<u8> = Vec::new();
    let mut last_seq: Option<u32> = None;

    while pos < data.len() {
        let head = pos.checked_add(8).ok_or_else(|| ImageError::Parse("chunk header overflow".into()))?;
        if head > data.len() { return Err(ImageError::Parse("truncated chunk header".into())); }
        let len = be32(&data[pos..pos + 4]);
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
                if len != 13 || ihdr.is_some() { return Err(ImageError::Parse("bad IHDR".into())); }
                let mut h = [0u8; 13];
                h.copy_from_slice(body);
                ihdr = Some(h);
            }
            b"acTL" => {
                if (len != 6 && len != 8) || actl.is_some() { return Err(ImageError::Parse("bad acTL".into())); }
                let n = be32(&body[..4]);
                if n == 0 || n > MAX_FRAMES { return Err(ImageError::Unsupported("APNG frame count".into())); }
                let plays = if len == 8 {
                    be32(&body[4..8]).min(u16::MAX as usize) as u16
                } else {
                    u16::from_be_bytes(body[4..6].try_into().unwrap())
                };
                actl = Some(Actl { frames: n, plays });
            }
            b"fcTL" => {
                if len != 26 { return Err(ImageError::Parse("bad fcTL".into())); }
                if let Some(f) = pending.take() { frames.push((f, std::mem::take(&mut frame_idat))); }
                let seq = u32::from_be_bytes(body[..4].try_into().unwrap());
                if last_seq.map_or(false, |s| seq <= s) {
                    return Err(ImageError::Parse("APNG sequence numbers out of order".into()));
                }
                last_seq = Some(seq);
                let den = u16::from_be_bytes(body[16..18].try_into().unwrap()) as u32;
                let num = u16::from_be_bytes(body[18..20].try_into().unwrap()) as u32;
                pending = Some(Fctl {
                    width: be32(&body[4..8]),
                    height: be32(&body[8..12]),
                    x: be32(&body[12..16]),
                    y: be32(&body[20..24]),
                    delay_ms: if den == 0 { 100 } else { num.saturating_mul(1000) / den },
                    dispose_op: body[24],
                    blend_op: body[25],
                });
            }
            b"IDAT" => {
                if pending.is_some() { frame_idat.extend_from_slice(body); }
                else { default_idat.extend_from_slice(body); }
            }
            b"fdAT" => {
                if len < 4 || pending.is_none() { return Err(ImageError::Parse("bad fdAT".into())); }
                let seq = u32::from_be_bytes(body[..4].try_into().unwrap());
                if last_seq.map_or(false, |s| seq <= s) {
                    return Err(ImageError::Parse("APNG sequence numbers out of order".into()));
                }
                last_seq = Some(seq);
                frame_idat.extend_from_slice(&body[4..]);
            }
            b"IEND" => break,
            _ => {
                if typ[0] & 0x20 == 0 { return Err(ImageError::Unsupported("unknown critical PNG chunk".into())); }
            }
        }
        pos = end;
    }

    let actl = actl.ok_or_else(|| ImageError::Unsupported("not an APNG".into()))?;
    let ihdr = ihdr.ok_or_else(|| ImageError::Parse("missing IHDR".into()))?;
    let width = be32(&ihdr[..4]);
    let height = be32(&ihdr[4..8]);
    if let Some(f) = pending.take() { frames.push((f, frame_idat)); }
    if frames.len() != actl.frames { return Err(ImageError::Parse("APNG frame count mismatch".into())); }
    if frames.is_empty() { return Err(ImageError::Parse("APNG has no frames".into())); }

    let mut canvas = if default_idat.is_empty() {
        Image::new(width, height)
    } else {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png_chunk(&mut png, b"IHDR", &ihdr);
        png_chunk(&mut png, b"IDAT", &default_idat);
        png_chunk(&mut png, b"IEND", &[]);
        decode_png(&png)?
    };
    if (canvas.width, canvas.height) != (width, height) {
        return Err(ImageError::Parse("APNG IHDR mismatch".into()));
    }

    let mut out = Vec::with_capacity(frames.len());
    let mut prev: Option<Fctl> = None;
    let mut saved: Option<Image> = None;
    for (f, compressed) in frames {
        if let Some(p) = &prev { dispose(&mut canvas, p, &saved); }
        saved = if f.dispose_op == 2 { Some(canvas.clone()) } else { None };
        let frame = decode_frame(&ihdr, &compressed, &f)?;
        blend(&mut canvas, &frame, &f)?;
        out.push(AnimationFrame {
            image: canvas.clone(),
            delay_ms: f.delay_ms,
            dispose_op: f.dispose_op,
            blend_op: f.blend_op,
        });
        prev = Some(f);
    }
    Ok(Animation { width, height, loop_count: actl.plays, frames: out })
}
