//! Minimal GIF decoder: LZW, global/local palettes, interlace, frame blending.

use crate::{Image, ImageError};

fn le16(bytes: &[u8]) -> usize { u16::from_le_bytes([bytes[0], bytes[1]]) as usize }

fn read_subblocks(data: &[u8], pos: &mut usize) -> Result<Vec<u8>, ImageError> {
    let mut out = Vec::new();
    loop {
        let size = *data.get(*pos).ok_or_else(|| ImageError::Parse("truncated GIF block".into()))? as usize;
        *pos += 1;
        if size == 0 { break; }
        if *pos + size > data.len() { return Err(ImageError::Parse("truncated GIF data".into())); }
        out.extend_from_slice(&data[*pos..*pos + size]);
        *pos += size;
    }
    Ok(out)
}

fn lzw_decode(data: &[u8], min_code_size: u8, expected: usize) -> Result<Vec<u8>, ImageError> {
    let clear_code = 1u16 << min_code_size;
    let end_code = clear_code + 1;
    let reset = || -> Vec<Vec<u8>> {
        let mut table = Vec::with_capacity(4096);
        for i in 0..clear_code { table.push(vec![i as u8]); }
        table.push(Vec::new());
        table.push(Vec::new());
        table
    };
    let mut dictionary = reset();
    let mut code_size = min_code_size + 1;
    let mut bit_pos = 0usize;
    let mut previous: Option<Vec<u8>> = None;
    let mut out = Vec::with_capacity(expected);

    while bit_pos + code_size as usize <= data.len() * 8 {
        let mut code = 0u16;
        for i in 0..code_size {
            let byte = data[bit_pos / 8];
            let bit = (byte >> (bit_pos % 8)) & 1;
            code |= (bit as u16) << i;
            bit_pos += 1;
        }
        if code == clear_code {
            dictionary = reset();
            code_size = min_code_size + 1;
            previous = None;
            continue;
        }
        if code == end_code { break; }
        let entry = if (code as usize) < dictionary.len() {
            dictionary[code as usize].clone()
        } else if let Some(prev) = &previous {
            if code as usize == dictionary.len() {
                let mut next = prev.clone();
                next.push(prev[0]);
                next
            } else {
                return Err(ImageError::Parse("bad LZW code".into()));
            }
        } else {
            return Err(ImageError::Parse("bad LZW code".into()));
        };
        if entry.len() > 8192 { return Err(ImageError::Parse("LZW chain too long".into())); }
        out.extend_from_slice(&entry);
        if out.len() > expected * 4 { return Err(ImageError::Parse("LZW output overflow".into())); }
        if let Some(prev) = &previous {
            let mut next = prev.clone();
            next.push(entry[0]);
            dictionary.push(next);
            if dictionary.len() == (1usize << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        previous = Some(entry);
    }
    if out.len() < expected {
        out.resize(expected, 0);
    }
    out.truncate(expected);
    Ok(out)
}

fn interlace_rows(height: usize) -> Vec<usize> {
    let mut rows = Vec::with_capacity(height);
    for start in [0usize, 4, 2, 1] {
        let step = if start == 0 { 8 } else { 2 * start };
        let mut y = start;
        while y < height {
            rows.push(y);
            y += step;
        }
    }
    rows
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
    let mut global_palette = Vec::new();
    if packed & 0x80 != 0 {
        let size = 3 * (1usize << ((packed & 0x07) + 1));
        if pos + size > data.len() { return Err(ImageError::Parse("short global palette".into())); }
        global_palette.extend_from_slice(&data[pos..pos + size]);
        pos += size;
    }

    let mut image = Image::new(width, height);
    let mut transparent: Option<u8> = None;
    let mut disposal = 0u8;
    let mut frame_index = 0usize;

    loop {
        let marker = *data.get(pos).ok_or_else(|| ImageError::Parse("truncated GIF".into()))?;
        pos += 1;
        match marker {
            0x3b => break,
            0x21 => {
                let label = *data.get(pos).ok_or_else(|| ImageError::Parse("short GIF extension".into()))?;
                pos += 1;
                let block = read_subblocks(data, &mut pos)?;
                if label == 0xf9 && block.len() >= 4 {
                    disposal = (block[0] >> 2) & 0x07;
                    transparent = if block[0] & 0x01 != 0 { Some(block[3]) } else { None };
                }
            }
            0x2c => {
                if pos + 9 > data.len() { return Err(ImageError::Parse("short image descriptor".into())); }
                let left = le16(&data[pos..pos + 2]);
                let top = le16(&data[pos + 2..pos + 4]);
                let frame_w = le16(&data[pos + 4..pos + 6]);
                let frame_h = le16(&data[pos + 6..pos + 8]);
                let flags = data[pos + 8];
                pos += 9;
                let mut palette = if flags & 0x80 != 0 {
                    let size = 3 * (1usize << ((flags & 0x07) + 1));
                    if pos + size > data.len() { return Err(ImageError::Parse("short local palette".into())); }
                    let entries = data[pos..pos + size].to_vec();
                    pos += size;
                    entries
                } else {
                    global_palette.clone()
                };
                if palette.is_empty() { palette = vec![0; 768]; }
                let min_code_size = *data.get(pos)
                    .ok_or_else(|| ImageError::Parse("short LZW header".into()))?;
                pos += 1;
                let compressed = read_subblocks(data, &mut pos)?;
                let indices = lzw_decode(&compressed, min_code_size, frame_w * frame_h)?;
                let rows = if flags & 0x40 != 0 { interlace_rows(frame_h) } else { (0..frame_h).collect() };

                if frame_index > 0 && disposal == 2 {
                    for y in top..(top + frame_h).min(height) {
                        for x in left..(left + frame_w).min(width) {
                            image.set(x, y, [0, 0, 0, 0]);
                        }
                    }
                }
                for (row, &source_y) in rows.iter().enumerate() {
                    if source_y >= frame_h { continue; }
                    for x in 0..frame_w {
                        let index = indices[source_y * frame_w + x] as usize;
                        if Some(index as u8) == transparent { continue; }
                        if index * 3 + 2 >= palette.len() { continue; }
                        let px = [
                            palette[index * 3],
                            palette[index * 3 + 1],
                            palette[index * 3 + 2],
                            255,
                        ];
                        let dx = left + x;
                        let dy = top + row;
                        if dx < width && dy < height {
                            if frame_index == 0 { image.set(dx, dy, px); }
                            else { image.blend(dx, dy, px); }
                        }
                    }
                }
                frame_index += 1;
                if disposal == 3 && frame_index == 1 { break; }
            }
            _ => return Err(ImageError::Parse(format!("unexpected GIF marker {marker}"))),
        }
    }
    Ok(image)
}
