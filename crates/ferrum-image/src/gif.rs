//! Minimal GIF decoder: streaming LZW, global/local palettes, interlace, disposal.

use crate::{Image, ImageError};

const MAX_CODES: usize = 4096;
const MAX_FRAME_PIXELS: usize = 16_000_000;
const BLACK_PALETTE: [u8; 768] = [0; 768];

fn le16(bytes: &[u8]) -> usize { u16::from_le_bytes([bytes[0], bytes[1]]) as usize }

/// Skip a chain of sub-blocks. Returns false and parks `pos` at EOF if truncated.
fn skip_subblocks(data: &[u8], pos: &mut usize) -> bool {
    loop {
        let Some(&size) = data.get(*pos) else { *pos = data.len(); return false; };
        *pos += 1;
        if size == 0 { return true; }
        let end = *pos + size as usize;
        if end > data.len() { *pos = data.len(); return false; }
        *pos = end;
    }
}

fn finish_subblocks(data: &[u8], mut pos: usize) -> usize {
    while let Some(&size) = data.get(pos) {
        pos += 1;
        if size == 0 { return pos; }
        let end = pos + size as usize;
        if end > data.len() { return data.len(); }
        pos = end;
    }
    data.len()
}

/// Graphic Control Extension: only the first four payload bytes matter.
fn read_gce(data: &[u8], pos: &mut usize) -> Option<(u8, Option<u8>)> {
    let mut fields = [0u8; 4];
    let mut filled = 0usize;
    loop {
        let Some(&size) = data.get(*pos) else { *pos = data.len(); return None; };
        *pos += 1;
        if size == 0 {
            if filled < 4 { return None; }
            let flags = fields[0];
            return Some(((flags >> 2) & 0x07, if flags & 1 != 0 { Some(fields[3]) } else { None }));
        }
        let end = *pos + size as usize;
        if end > data.len() { *pos = data.len(); return None; }
        let take = (size as usize).min(4 - filled);
        fields[filled..filled + take].copy_from_slice(&data[*pos..*pos + take]);
        filled += take;
        *pos = end;
    }
}

/// LSB-first bit reader over GIF data sub-blocks. No intermediate copy of the
/// compressed stream is needed; `finish` consumes whatever sub-blocks remain.
struct LzwBits<'a> {
    data: &'a [u8],
    pos: usize,
    block: &'a [u8],
    block_pos: usize,
    byte: u8,
    bit: u8,
    terminated: bool,
}

impl<'a> LzwBits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos, block: &[], block_pos: 0, byte: 0, bit: 0, terminated: false }
    }

    fn read(&mut self, width: u8) -> Option<u16> {
        let mut value = 0u16;
        let mut shift = 0u8;
        let mut left = width;
        while left > 0 {
            if self.bit == 0 {
                if self.block_pos == self.block.len() {
                    let Some(&size) = self.data.get(self.pos) else { self.terminated = true; return None; };
                    self.pos += 1;
                    if size == 0 { self.terminated = true; return None; }
                    let end = self.pos + size as usize;
                    if end > self.data.len() { self.terminated = true; return None; }
                    self.block = &self.data[self.pos..end];
                    self.pos = end;
                    self.block_pos = 0;
                }
                self.byte = self.block[self.block_pos];
                self.block_pos += 1;
            }
            let take = left.min(8 - self.bit);
            value |= (((self.byte >> self.bit) as u16) & ((1u16 << take) - 1)) << shift;
            self.bit += take;
            if self.bit == 8 { self.bit = 0; }
            shift += take;
            left -= take;
        }
        Some(value)
    }

    fn finish(self) -> usize {
        if self.terminated { self.pos } else { finish_subblocks(self.data, self.pos) }
    }
}

/// Decode one pass of an image data block into `out`. GIF encoders in the wild
/// disagree on the one-code-lag code-size switch, so callers try both.
fn lzw_pass(
    data: &[u8],
    pos: &mut usize,
    min_code_size: u8,
    out: &mut Vec<u8>,
    early_change: bool,
) -> Result<(), ImageError> {
    if !(2..=11).contains(&min_code_size) {
        *pos = finish_subblocks(data, *pos);
        return Err(ImageError::Parse("bad LZW min code size".into()));
    }
    let clear = 1u16 << min_code_size;
    let end = clear + 1;
    let mut next = end + 1;
    let mut code_size = min_code_size + 1;
    let mut previous: Option<u16> = None;

    // prefix/suffix/first describe each dictionary entry as a chain of codes;
    // no per-entry allocation and no cloning of pixel chains per output code.
    let mut prefix = [0u16; MAX_CODES];
    let mut suffix = [0u8; MAX_CODES];
    let mut first = [0u8; MAX_CODES];
    for i in 0..clear as usize { suffix[i] = i as u8; first[i] = i as u8; }
    let mut stack = [0u8; MAX_CODES];

    let mut bits = LzwBits::new(data, *pos);
    out.clear();
    loop {
        let Some(code) = bits.read(code_size) else { break; };
        if code == clear {
            next = end + 1;
            code_size = min_code_size + 1;
            previous = None;
            continue;
        }
        if code == end { break; }
        if code > next || (code == next && previous.is_none()) {
            *pos = bits.finish();
            return Err(ImageError::Parse("bad LZW code".into()));
        }

        let mut len = 0usize;
        if code == next {
            // KwKwK: previous entry plus its own first byte.
            let prev = previous.unwrap() as usize;
            stack[len] = first[prev];
            len += 1;
            let mut c = prev;
            while c >= clear as usize {
                if len == MAX_CODES { *pos = bits.finish(); return Err(ImageError::Parse("LZW chain too long".into())); }
                stack[len] = suffix[c];
                len += 1;
                c = prefix[c] as usize;
            }
            stack[len] = c as u8;
            len += 1;
        } else {
            let mut c = code as usize;
            while c >= clear as usize {
                if len == MAX_CODES { *pos = bits.finish(); return Err(ImageError::Parse("LZW chain too long".into())); }
                stack[len] = suffix[c];
                len += 1;
                c = prefix[c] as usize;
            }
            stack[len] = c as u8;
            len += 1;
        }
        for i in (0..len).rev() { out.push(stack[i]); }

        if let Some(prev) = previous {
            let p = prev as usize;
            if (next as usize) < MAX_CODES {
                let cur_first = if code == next { first[p] } else { first[code as usize] };
                prefix[next as usize] = prev;
                suffix[next as usize] = cur_first;
                first[next as usize] = first[p];
                next += 1;
                let threshold = if early_change { next + 1 } else { next };
                if threshold == (1u16 << code_size) && code_size < 12 { code_size += 1; }
            }
        }
        previous = Some(code);
    }
    *pos = bits.finish();
    Ok(())
}

/// Pick the code-size convention that yields the most pixels; stop early when
/// a pass already filled the frame.
fn lzw_decode(
    data: &[u8],
    pos: &mut usize,
    min_code_size: u8,
    expected: usize,
    out: &mut Vec<u8>,
    alt: &mut Vec<u8>,
) -> Result<(), ImageError> {
    let start = *pos;
    let mut first_pos = start;
    let first = lzw_pass(data, &mut first_pos, min_code_size, out, false);
    if first.is_ok() && out.len() >= expected { *pos = first_pos; return Ok(()); }

    let mut second_pos = start;
    match lzw_pass(data, &mut second_pos, min_code_size, alt, true) {
        Ok(()) if first.is_err() || alt.len() > out.len() => {
            out.clear();
            out.extend_from_slice(alt);
            *pos = second_pos;
            Ok(())
        }
        Ok(()) => { *pos = first_pos; first }
        Err(e) if first.is_err() => { *pos = first_pos; Err(e) }
        Err(_) => { *pos = first_pos; first }
    }
}

/// Source-row order for GIF interlacing; no heap allocation.
enum RowOrder {
    Plain { y: usize, height: usize },
    Interlaced { height: usize, group: usize, next: usize },
}

impl RowOrder {
    fn new(height: usize, interlaced: bool) -> Self {
        if interlaced { Self::Interlaced { height, group: 0, next: 0 } } else { Self::Plain { y: 0, height } }
    }
}

impl Iterator for RowOrder {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Plain { y, height } => {
                if *y >= *height { return None; }
                let row = *y;
                *y += 1;
                Some(row)
            }
            Self::Interlaced { height, group, next } => {
                const STARTS: [usize; 4] = [0, 4, 2, 1];
                const STEPS: [usize; 4] = [8, 8, 4, 2];
                while *group < 4 {
                    let row = *next;
                    if row < *height {
                        *next += STEPS[*group];
                        return Some(row);
                    }
                    *group += 1;
                    if *group < 4 { *next = STARTS[*group]; }
                }
                None
            }
        }
    }
}

fn clear_rect(image: &mut Image, (left, top, width, height): (usize, usize, usize, usize)) {
    let x_end = left.saturating_add(width).min(image.width);
    let y_end = top.saturating_add(height).min(image.height);
    for y in top..y_end {
        let mut offset = (y * image.width + left) * 4;
        for _ in left..x_end {
            image.data[offset..offset + 4].fill(0);
            offset += 4;
        }
    }
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if data.len() < 13 || !data.starts_with(b"GIF8") {
        return Err(ImageError::Parse("bad GIF signature".into()));
    }
    let width = le16(&data[6..8]);
    let height = le16(&data[8..10]);
    if width == 0 || height == 0 || width * height > 4_000_000 {
        return Err(ImageError::Parse("bad GIF size".into()));
    }
    let packed = data[10];
    let mut pos = 13usize;
    let mut global_storage = Vec::new();
    if packed & 0x80 != 0 {
        let size = 3 * (1usize << ((packed & 0x07) + 1));
        if pos + size > data.len() { return Err(ImageError::Parse("short global palette".into())); }
        global_storage.extend_from_slice(&data[pos..pos + size]);
        pos += size;
    }
    let global_palette: &[u8] = &global_storage;

    let mut image = Image::new(width, height);
    let mut indices = Vec::new();
    let mut alt_indices = Vec::new();
    let mut pending_gce: Option<(u8, Option<u8>)> = None;
    let mut prev_disposal = 0u8;
    let mut prev_rect = (0usize, 0usize, 0usize, 0usize);
    let mut saved_canvas: Option<Vec<u8>> = None;

    'blocks: loop {
        let Some(&marker) = data.get(pos) else { break; };
        pos += 1;
        match marker {
            0x3b => break,
            0x21 => {
                let Some(&label) = data.get(pos) else { break; };
                pos += 1;
                if label == 0xf9 {
                    match read_gce(data, &mut pos) {
                        Some(gce) => pending_gce = Some(gce),
                        None => break 'blocks,
                    }
                } else if !skip_subblocks(data, &mut pos) {
                    break 'blocks;
                }
            }
            0x2c => {
                if pos + 9 > data.len() { break 'blocks; }
                let left = le16(&data[pos..pos + 2]);
                let top = le16(&data[pos + 2..pos + 4]);
                let frame_w = le16(&data[pos + 4..pos + 6]);
                let frame_h = le16(&data[pos + 6..pos + 8]);
                let flags = data[pos + 8];
                pos += 9;

                let (disposal, transparent) = pending_gce.take().unwrap_or((0, None));
                if prev_disposal == 2 { clear_rect(&mut image, prev_rect); }
                if prev_disposal == 3 {
                    if let Some(canvas) = saved_canvas.take() { image.data = canvas; }
                }
                if disposal == 3 { saved_canvas = Some(image.data.clone()); }

                let local_storage;
                let palette: &[u8] = if flags & 0x80 != 0 {
                    let size = 3 * (1usize << ((flags & 0x07) + 1));
                    if pos + size > data.len() { break 'blocks; }
                    local_storage = data[pos..pos + size].to_vec();
                    pos += size;
                    &local_storage
                } else {
                    global_palette
                };
                let palette = if palette.is_empty() { &BLACK_PALETTE[..] } else { palette };

                let Some(&min_code_size) = data.get(pos) else { break 'blocks; };
                pos += 1;
                let pixels = frame_w.checked_mul(frame_h).unwrap_or(usize::MAX);
                if min_code_size < 2 || min_code_size > 11 || pixels == 0 || pixels > MAX_FRAME_PIXELS {
                    if !skip_subblocks(data, &mut pos) { break 'blocks; }
                    prev_disposal = disposal;
                    prev_rect = (left, top, frame_w, frame_h);
                    continue;
                }
                if lzw_decode(data, &mut pos, min_code_size, pixels, &mut indices, &mut alt_indices).is_err() {
                    prev_disposal = disposal;
                    prev_rect = (left, top, frame_w, frame_h);
                    continue;
                }

                let count = indices.len().min(pixels);
                let x_limit = width.saturating_sub(left).min(frame_w);
                for (chunk, source_row) in RowOrder::new(frame_h, flags & 0x40 != 0).enumerate() {
                    let available = count.saturating_sub(chunk * frame_w);
                    if available == 0 { break; }
                    let row_end = x_limit.min(available);
                    let dy = top + source_row;
                    if dy >= height || row_end == 0 { continue; }
                    let mut offset = (dy * width + left) * 4;
                    let base = chunk * frame_w;
                    for x in 0..row_end {
                        let index = indices[base + x];
                        if Some(index) != transparent {
                            let p = index as usize * 3;
                            if p + 2 < palette.len() {
                                image.data[offset] = palette[p];
                                image.data[offset + 1] = palette[p + 1];
                                image.data[offset + 2] = palette[p + 2];
                                image.data[offset + 3] = 255;
                            }
                        }
                        offset += 4;
                    }
                }
                prev_disposal = disposal;
                prev_rect = (left, top, frame_w, frame_h);
            }
            _ => return Err(ImageError::Parse(format!("unexpected GIF marker {marker}"))),
        }
    }
    Ok(image)
}
