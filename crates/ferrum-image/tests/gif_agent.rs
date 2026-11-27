use ferrum_image::decode_gif;
use std::collections::HashMap;

struct Bits { bytes: Vec<u8>, bit: u8 }

impl Bits {
    fn new() -> Self { Self { bytes: Vec::new(), bit: 0 } }
    fn write(&mut self, value: u16, width: u8) {
        for i in 0..width {
            if self.bit == 0 { self.bytes.push(0); }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= (((value >> i) & 1) as u8) << self.bit;
            self.bit += 1;
            if self.bit == 8 { self.bit = 0; }
        }
    }
}

fn rgba(index: u8) -> [u8; 4] {
    match index {
        0 => [0, 0, 0, 255],
        1 => [255, 0, 0, 255],
        2 => [0, 255, 0, 255],
        _ => [0, 0, 255, 255],
    }
}

fn subblocks(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in raw.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0);
    out
}

fn code_of(w: &[u8], dict: &HashMap<Vec<u8>, u16>) -> u16 {
    if w.len() == 1 { w[0] as u16 } else { dict[w] }
}

fn encode_lzw(pixels: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let end = clear + 1;
    let mut next = end + 1;
    let mut code_size = min_code_size + 1;
    let mut bits = Bits::new();
    let mut dict: HashMap<Vec<u8>, u16> = HashMap::new();
    bits.write(clear, code_size);
    let mut w = vec![pixels[0]];
    for &c in &pixels[1..] {
        let mut candidate = w.clone();
        candidate.push(c);
        if dict.contains_key(&candidate) {
            w = candidate;
        } else {
            bits.write(code_of(&w, &dict), code_size);
            if next < 4096 {
                dict.insert(candidate, next);
                next += 1;
                if next == (1u16 << code_size) && code_size < 12 { code_size += 1; }
            }
            w = vec![c];
        }
    }
    bits.write(code_of(&w, &dict), code_size);
    bits.write(end, code_size);
    bits.bytes
}

fn encode_clear_each(pixels: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let end = clear + 1;
    let mut bits = Bits::new();
    bits.write(clear, min_code_size + 1);
    for &p in pixels {
        bits.write(clear, min_code_size + 1);
        bits.write(p as u16, min_code_size + 1);
    }
    bits.write(end, min_code_size + 1);
    bits.bytes
}

fn interlaced_rows(height: usize) -> Vec<usize> {
    let mut rows = Vec::new();
    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < height { rows.push(y); y += step; }
    }
    rows
}

struct Frame {
    left: u16,
    top: u16,
    w: u16,
    h: u16,
    pixels: Vec<u8>,
    interlaced: bool,
    disposal: u8,
    transparent: Option<u8>,
    raw_lzw: Option<Vec<u8>>,
    clear_each: bool,
}

impl Frame {
    fn new(w: usize, h: usize, pixels: Vec<u8>) -> Self {
        Self { left: 0, top: 0, w: w as u16, h: h as u16, pixels, interlaced: false,
               disposal: 0, transparent: None, raw_lzw: None, clear_each: false }
    }
    fn at(mut self, x: usize, y: usize) -> Self { self.left = x as u16; self.top = y as u16; self }
    fn dispose(mut self, d: u8, t: Option<u8>) -> Self { self.disposal = d; self.transparent = t; self }
    fn interlaced(mut self) -> Self { self.interlaced = true; self }
    fn raw(mut self, bytes: Vec<u8>) -> Self { self.raw_lzw = Some(bytes); self }
    fn clear_each(mut self) -> Self { self.clear_each = true; self }
}

struct Gif {
    w: u16,
    h: u16,
    palette: Vec<u8>,
    palette_bits: u8,
    frames: Vec<Frame>,
}

impl Gif {
    fn new(w: usize, h: usize) -> Self {
        Self { w: w as u16, h: h as u16,
               palette: vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255],
               palette_bits: 1, frames: Vec::new() }
    }
    fn frame(mut self, f: Frame) -> Self { self.frames.push(f); self }
    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::from(&b"GIF89a"[..]);
        out.extend_from_slice(&self.w.to_le_bytes());
        out.extend_from_slice(&self.h.to_le_bytes());
        out.push(0x80 | (7 << 4) | self.palette_bits);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&self.palette);
        for f in &self.frames {
            if f.disposal != 0 || f.transparent.is_some() {
                let flags = (f.disposal << 2) | f.transparent.is_some() as u8;
                out.extend_from_slice(&[0x21, 0xf9, 0x04, flags, 0, 0,
                                        f.transparent.unwrap_or(0), 0]);
            }
            out.push(0x2c);
            out.extend_from_slice(&f.left.to_le_bytes());
            out.extend_from_slice(&f.top.to_le_bytes());
            out.extend_from_slice(&f.w.to_le_bytes());
            out.extend_from_slice(&f.h.to_le_bytes());
            out.push(if f.interlaced { 0x40 } else { 0 });
            out.push(2);
            let order: Vec<usize> = if f.interlaced {
                interlaced_rows(f.h as usize)
            } else {
                (0..f.h as usize).collect()
            };
            let mut ordered = Vec::with_capacity(f.pixels.len());
            for y in order { ordered.extend_from_slice(&f.pixels[y * f.w as usize..(y + 1) * f.w as usize]); }
            let raw = match &f.raw_lzw {
                Some(bytes) => bytes.clone(),
                None if f.clear_each => subblocks(&encode_clear_each(&ordered, 2)),
                None => subblocks(&encode_lzw(&ordered, 2)),
            };
            out.extend_from_slice(&raw);
        }
        out.push(0x3b);
        out
    }
}

#[test]
fn lzw_growth_and_clear_recovery() {
    let (w, h) = (96, 64);
    let pixels: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| ((x * 7 + y * 13 + (x ^ y)) % 4) as u8)).collect();
    for clear_each in [false, true] {
        let gif = Gif::new(w, h).frame(if clear_each {
            Frame::new(w, h, pixels.clone()).clear_each()
        } else {
            Frame::new(w, h, pixels.clone())
        });
        let image = decode_gif(&gif.bytes()).unwrap();
        for y in 0..h {
            for x in 0..w {
                assert_eq!(image.get(x, y), rgba(pixels[y * w + x]), "x={x} y={y}");
            }
        }
    }
}

#[test]
fn interlaced_rows_are_placed_in_order() {
    let (w, h) = (8, 8);
    let pixels: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| ((x + y) % 4) as u8)).collect();
    let gif = Gif::new(w, h).frame(Frame::new(w, h, pixels.clone()).interlaced());
    let image = decode_gif(&gif.bytes()).unwrap();
    for y in 0..h {
        for x in 0..w {
            assert_eq!(image.get(x, y), rgba(pixels[y * w + x]), "x={x} y={y}");
        }
    }
}

#[test]
fn transparency_and_disposal_2() {
    let gif = Gif::new(4, 2)
        .frame(Frame::new(4, 2, vec![1; 8]))
        .frame(Frame::new(2, 2, vec![0, 2, 3, 0]).at(1, 0).dispose(1, Some(0)))
        .frame(Frame::new(2, 2, vec![0; 4]).dispose(2, Some(0)))
        .frame(Frame::new(1, 1, vec![2]).dispose(0, None));
    let image = decode_gif(&gif.bytes()).unwrap();
    assert_eq!(image.get(0, 0), [0, 255, 0, 255]);
    assert_eq!(image.get(0, 1), [0, 0, 0, 0]);
    assert_eq!(image.get(1, 0), [0, 0, 0, 0]);
    assert_eq!(image.get(2, 0), [0, 255, 0, 255]);
    assert_eq!(image.get(2, 1), [255, 0, 0, 255]);
    assert_eq!(image.get(3, 0), [255, 0, 0, 255]);
}

#[test]
fn disposal_3_restores_previous_canvas() {
    let gif = Gif::new(3, 1)
        .frame(Frame::new(3, 1, vec![1, 1, 1]))
        .frame(Frame::new(1, 1, vec![2]).dispose(3, None))
        .frame(Frame::new(1, 1, vec![3]).at(1, 0));
    let image = decode_gif(&gif.bytes()).unwrap();
    assert_eq!(image.get(0, 0), [255, 0, 0, 255]);
    assert_eq!(image.get(1, 0), [0, 0, 255, 255]);
    assert_eq!(image.get(2, 0), [255, 0, 0, 255]);
}

#[test]
fn bad_and_truncated_frames_do_not_destroy_good_pixels() {
    // clear (4) followed by undefined code (7) at 3 bits: 0b00111100
    let bad = Gif::new(2, 1)
        .frame(Frame::new(2, 1, vec![1, 1]))
        .frame(Frame::new(2, 1, vec![2, 2]).raw(subblocks(&[0x3c])))
        .frame(Frame::new(1, 1, vec![3]).at(1, 0));
    let image = decode_gif(&bad.bytes()).unwrap();
    assert_eq!(image.get(0, 0), [255, 0, 0, 255]);
    assert_eq!(image.get(1, 0), [0, 0, 255, 255]);

    // clear then one literal, then EOF: only the first pixel is drawn.
    let truncated = Gif::new(2, 1)
        .frame(Frame::new(2, 1, vec![2, 2]).raw(subblocks(&[0x14])));
    let image = decode_gif(&truncated.bytes()).unwrap();
    assert_eq!(image.get(0, 0), [0, 255, 0, 255]);
    assert_eq!(image.get(1, 0), [0, 0, 0, 0]);

    let full = Gif::new(2, 1).frame(Frame::new(2, 1, vec![1, 1])).bytes();
    assert!(decode_gif(&full[..full.len() - 1]).is_ok());
}

#[test]
fn palette_index_out_of_range_is_transparent() {
    let mut gif = Gif::new(2, 1).frame(Frame::new(2, 1, vec![3, 1]));
    gif.palette = vec![255, 0, 0, 0, 255, 0];
    gif.palette_bits = 0;
    let image = decode_gif(&gif.bytes()).unwrap();
    assert_eq!(image.get(0, 0), [0, 0, 0, 0]);
    assert_eq!(image.get(1, 0), [0, 255, 0, 255]);
}
