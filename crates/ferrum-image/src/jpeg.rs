//! Baseline sequential JPEG decoder: JFIF, 8-bit, Huffman, no progressive.

use crate::{Image, ImageError};

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// Short codes live in a small 256-entry table (cache friendly); the few
// longer codes are searched by length with binary search instead of a 64K
// lookup table that thrashes the cache on every symbol.
#[derive(Clone, Default)]
struct Huffman {
    fast: Vec<u16>,
    slow: [Vec<(u16, u8)>; 17],
}

impl Huffman {
    fn from_counts(counts: &[u8; 16], symbols: &[u8]) -> Result<Self, ImageError> {
        if symbols.is_empty() {
            return Err(ImageError::Parse("empty DHT".into()));
        }
        let mut fast = vec![0u16; 256];
        let mut slow: [Vec<(u16, u8)>; 17] = std::array::from_fn(|_| Vec::new());
        let mut code = 0u32;
        let mut index = 0usize;
        for len in 1..=16usize {
            let count = counts[len - 1] as u32;
            if code + count > (1u32 << len) {
                return Err(ImageError::Parse("overfull DHT".into()));
            }
            for _ in 0..count {
                let symbol = *symbols.get(index)
                    .ok_or_else(|| ImageError::Parse("short DHT".into()))?;
                if len <= 8 {
                    let entry = ((len as u16) << 8) | symbol as u16;
                    let step = 1usize << (8 - len);
                    let start = (code as usize) * step;
                    for slot in start..start + step {
                        fast[slot] = entry;
                    }
                } else {
                    slow[len].push((code as u16, symbol));
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        if index != symbols.len() {
            return Err(ImageError::Parse("extra DHT symbols".into()));
        }
        Ok(Self { fast, slow })
    }

    fn decode(&self, reader: &mut BitReader) -> Result<u8, ImageError> {
        if self.fast.len() != 256 {
            return Err(ImageError::Parse("missing Huffman table".into()));
        }
        let (prefix, available) = reader.peek(8)?;
        let entry = self.fast[prefix as usize];
        if entry != 0 {
            let len = (entry >> 8) as u8;
            // peek pads missing bits with ones at the end of a scan. A code
            // may only be accepted when all its bits came from the stream.
            if len > available {
                return Err(ImageError::Parse("truncated JPEG scan".into()));
            }
            reader.consume(len);
            return Ok(entry as u8);
        }
        for len in 9..=16u8 {
            let (code, available) = reader.peek(len)?;
            if available < len {
                return Err(ImageError::Parse("truncated JPEG scan".into()));
            }
            if let Ok(i) = self.slow[len as usize].binary_search_by_key(&code, |&(c, _)| c) {
                reader.consume(len);
                return Ok(self.slow[len as usize][i].1);
            }
        }
        Err(ImageError::Parse("bad Huffman code".into()))
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u8,
    exhausted: bool,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, buf: 0, bits: 0, exhausted: false }
    }

    /// Fill the buffer with entropy bytes, stopping before any marker. Byte
    /// stuffing (0xff 0x00) is resolved here; markers belong to skip_restart.
    fn fill(&mut self, need: u8) -> Result<(), ImageError> {
        while self.bits < need && !self.exhausted {
            if self.pos >= self.data.len() {
                self.exhausted = true;
                break;
            }
            let byte = if self.data[self.pos] == 0xff {
                let next = *self.data.get(self.pos + 1)
                    .ok_or_else(|| ImageError::Parse("truncated JPEG marker".into()))?;
                if next == 0x00 {
                    self.pos += 2;
                    0xff
                } else {
                    self.exhausted = true;
                    break;
                }
            } else {
                let byte = self.data[self.pos];
                self.pos += 1;
                byte
            };
            self.buf = (self.buf << 8) | byte as u64;
            self.bits += 8;
        }
        Ok(())
    }

    /// Return the next `count` bits, left-aligned. If the scan ended early,
    /// missing bits are padded with ones (JPEG padding convention) and the
    /// number of real bits is returned so callers can reject codes that
    /// extend past the end of the data.
    fn peek(&mut self, count: u8) -> Result<(u16, u8), ImageError> {
        self.fill(count)?;
        let available = self.bits.min(count);
        let value = if self.bits >= count {
            (self.buf >> (self.bits - count)) as u16
        } else {
            let missing = count - self.bits;
            ((self.buf << missing) | ((1u64 << missing) - 1)) as u16
        };
        Ok((value, available))
    }

    fn consume(&mut self, count: u8) {
        self.bits -= count;
        if self.bits == 0 {
            self.buf = 0;
        } else {
            self.buf &= (1u64 << self.bits) - 1;
        }
    }

    fn bits(&mut self, count: u8) -> Result<u16, ImageError> {
        self.fill(count)?;
        if self.bits < count {
            return Err(ImageError::Parse("truncated JPEG scan".into()));
        }
        let value = (self.buf >> (self.bits - count)) as u16;
        self.consume(count);
        Ok(value)
    }

    fn align(&mut self) {
        let drop = self.bits % 8;
        self.consume(drop);
    }

    fn skip_restart(&mut self, expected: u8) -> Result<(), ImageError> {
        self.align();
        // Any bytes buffered ahead of the restart marker are entropy padding
        // for the previous MCU and must not leak into the next one.
        self.buf = 0;
        self.bits = 0;
        self.exhausted = false;
        let mut at = self.pos;
        while at < self.data.len() && self.data[at] == 0xff {
            let marker = *self.data.get(at + 1)
                .ok_or_else(|| ImageError::Parse("truncated restart".into()))?;
            if marker == 0xff {
                at += 1;
                continue;
            }
            if marker == expected {
                self.pos = at + 2;
                return Ok(());
            }
            return Err(ImageError::Parse("bad restart marker".into()));
        }
        Err(ImageError::Parse("missing restart marker".into()))
    }
}

fn extend(value: u16, bits: u8) -> i32 {
    if bits == 0 { return 0; }
    if value < (1u16 << (bits - 1)) {
        value as i32 - (1i32 << bits) + 1
    } else {
        value as i32
    }
}

#[derive(Clone)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    quant: usize,
    dc: i64,
    blocks_x: usize,
    blocks_y: usize,
    samples: Vec<f32>,
}

struct PlaneMap {
    x: Vec<usize>,
    y: Vec<usize>,
}

fn idct_table() -> &'static [[f32; 8]; 8] {
    static TABLE: std::sync::OnceLock<[[f32; 8]; 8]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [[0.0f32; 8]; 8];
        for u in 0..8 {
            for x in 0..8 {
                let scale = if u == 0 { 1.0 / 2.0f64.sqrt() } else { 1.0 };
                // The /2 here folds the old final /4 into both passes.
                let value = ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos()
                    * scale * 0.5;
                table[u][x] = value as f32;
            }
        }
        table
    })
}

/// Separable 2-D IDCT. The old version did two full 64x8 f64 passes and
/// converted every coefficient; this does the same math in f32 with a
/// precomputed matrix and no f64 traffic in the hot loop.
fn idct(block: &[f32; 64]) -> [f32; 64] {
    let matrix = idct_table();
    let mut temp = [0.0f32; 64];
    for y in 0..8 {
        let row = &block[y * 8..y * 8 + 8];
        for x in 0..8 {
            let mut sum = 0.0f32;
            for u in 0..8 { sum += row[u] * matrix[u][x]; }
            temp[y * 8 + x] = sum;
        }
    }
    let mut out = [0.0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for v in 0..8 { sum += temp[v * 8 + x] * matrix[v][y]; }
            out[y * 8 + x] = sum + 128.0;
        }
    }
    out
}

/// A block with no AC energy is constant: its IDCT is simply DC / 8.
fn dc_block(dc: f32) -> [f32; 64] {
    let value = dc * 0.125 + 128.0;
    [value; 64]
}

fn decode_block(
    reader: &mut BitReader, dc: &mut i64, quant: &[u16; 64],
    dc_table: &Huffman, ac_table: &Huffman,
) -> Result<[f32; 64], ImageError> {
    let mut block = [0.0f32; 64];
    let category = dc_table.decode(reader)?;
    if category > 16 { return Err(ImageError::Parse("bad DC category".into())); }
    *dc += extend(reader.bits(category)?, category) as i64;
    block[0] = (*dc as f32) * quant[0] as f32;

    let mut has_ac = false;
    let mut k = 1usize;
    while k < 64 {
        let symbol = ac_table.decode(reader)?;
        if symbol == 0 { break; }
        if symbol == 0xf0 {
            k += 16;
            continue;
        }
        let run = (symbol >> 4) as usize;
        let size = symbol & 0x0f;
        if size == 0 || k + run >= 64 { return Err(ImageError::Parse("bad AC symbol".into())); }
        k += run;
        let value = extend(reader.bits(size)?, size);
        let index = ZIGZAG[k];
        if index >= 64 { return Err(ImageError::Parse("bad zigzag index".into())); }
        if value != 0 {
            has_ac = true;
            block[index] = value as f32 * quant[index] as f32;
        }
        k += 1;
    }
    if has_ac { Ok(idct(&block)) } else { Ok(dc_block(block[0])) }
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if data.len() < 4 || data[0] != 0xff || data[1] != 0xd8 {
        return Err(ImageError::Parse("bad JPEG signature".into()));
    }
    let mut quant_tables: Vec<[u16; 64]> = vec![[1; 64]; 4];
    let mut dc_tables: Vec<Huffman> = Vec::new();
    let mut ac_tables: Vec<Huffman> = Vec::new();
    let mut components: Vec<Component> = Vec::new();
    let mut width = 0usize;
    let mut height = 0usize;
    let mut restart_interval = 0usize;
    let mut scan_components: Vec<(usize, usize, usize)> = Vec::new();
    let mut pos = 2usize;

    while pos + 3 < data.len() {
        if data[pos] != 0xff { pos += 1; continue; }
        let mut marker = data[pos + 1];
        while marker == 0xff && pos + 2 < data.len() {
            pos += 1;
            marker = data[pos + 1];
        }
        pos += 2;
        if marker == 0xd9 { break; }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) { continue; }
        if pos + 2 > data.len() {
            return Err(ImageError::Parse("truncated JPEG segment".into()));
        }
        let length = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if length < 2 || pos + length > data.len() {
            return Err(ImageError::Parse("truncated JPEG segment".into()));
        }
        let body = &data[pos + 2..pos + length];
        match marker {
            0xdb => {
                let mut at = 0usize;
                while at < body.len() {
                    let precision = body[at] >> 4;
                    let id = (body[at] & 0x0f) as usize;
                    if precision > 1 || id >= quant_tables.len()
                        || at + 1 + 64 * (precision as usize + 1) > body.len() {
                        return Err(ImageError::Parse("bad DQT".into()));
                    }
                    at += 1;
                    for i in 0..64 {
                        let value = if precision == 0 {
                            body[at + i] as u16
                        } else {
                            u16::from_be_bytes([body[at + i * 2], body[at + i * 2 + 1]])
                        };
                        quant_tables[id][i] = value.max(1);
                    }
                    at += 64 * (precision as usize + 1);
                }
            }
            0xc0 => {
                if body.len() < 6 || body[0] != 8 {
                    return Err(ImageError::Unsupported("JPEG: need 8-bit baseline".into()));
                }
                height = u16::from_be_bytes([body[1], body[2]]) as usize;
                width = u16::from_be_bytes([body[3], body[4]]) as usize;
                let count = body[5] as usize;
                if count == 0 || count > 4 || body.len() < 6 + count * 3 {
                    return Err(ImageError::Parse("bad SOF0".into()));
                }
                components.clear();
                for i in 0..count {
                    let at = 6 + i * 3;
                    let h = (body[at + 1] >> 4) as usize;
                    let v = (body[at + 1] & 0x0f) as usize;
                    let id = body[at];
                    if h == 0 || v == 0 || h > 4 || v > 4
                        || body[at + 2] as usize >= quant_tables.len()
                        || components.iter().any(|c: &Component| c.id == id) {
                        return Err(ImageError::Unsupported("JPEG sampling".into()));
                    }
                    components.push(Component {
                        id, h, v, quant: body[at + 2] as usize,
                        dc: 0,
                        blocks_x: 0, blocks_y: 0, samples: Vec::new(),
                    });
                }
            }
            0xc1 | 0xc2 | 0xc3 | 0xc5 | 0xc6 | 0xc7 | 0xc9 | 0xca | 0xcb
            | 0xcd | 0xce | 0xcf => {
                return Err(ImageError::Unsupported("JPEG: unsupported SOF".into()));
            }
            0xc4 => {
                let mut at = 0usize;
                while at < body.len() {
                    let spec = body[at];
                    at += 1;
                    if at + 16 > body.len() { return Err(ImageError::Parse("bad DHT".into())); }
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&body[at..at + 16]);
                    at += 16;
                    let total: usize = counts.iter().map(|v| *v as usize).sum();
                    if at + total > body.len() { return Err(ImageError::Parse("bad DHT".into())); }
                    let table = Huffman::from_counts(&counts, &body[at..at + total])?;
                    at += total;
                    match spec >> 4 {
                        0 => {
                            let id = (spec & 0x0f) as usize;
                            if dc_tables.len() <= id { dc_tables.resize_with(id + 1, Huffman::default); }
                            dc_tables[id] = table;
                        }
                        1 => {
                            let id = (spec & 0x0f) as usize;
                            if ac_tables.len() <= id { ac_tables.resize_with(id + 1, Huffman::default); }
                            ac_tables[id] = table;
                        }
                        _ => return Err(ImageError::Unsupported("JPEG table class".into())),
                    }
                }
            }
            0xdd => {
                if body.len() < 2 { return Err(ImageError::Parse("bad DRI".into())); }
                restart_interval = u16::from_be_bytes([body[0], body[1]]) as usize;
            }
            0xda => {
                if body.len() < 4 { return Err(ImageError::Parse("bad SOS".into())); }
                let count = body[0] as usize;
                if count == 0 || count > components.len()
                    || body.len() < 1 + count * 2 + 3 {
                    return Err(ImageError::Parse("bad SOS".into()));
                }
                scan_components.clear();
                for i in 0..count {
                    let at = 1 + i * 2;
                    let id = body[at];
                    let table_spec = body[at + 1];
                    let Some(component) = components.iter().position(|c| c.id == id) else {
                        return Err(ImageError::Parse("unknown scan component".into()));
                    };
                    if scan_components.iter().any(|&(idx, _, _)| idx == component) {
                        return Err(ImageError::Parse("duplicate scan component".into()));
                    }
                    scan_components.push((component, (table_spec >> 4) as usize, (table_spec & 0x0f) as usize));
                }
                if body[1 + count * 2] != 0 || body[2 + count * 2] != 63 {
                    return Err(ImageError::Unsupported("JPEG: progressive/spectral selection".into()));
                }
                pos += length;
                break;
            }
            _ => {}
        }
        pos += length;
    }

    if width == 0 || height == 0 || components.is_empty() || scan_components.is_empty() {
        return Err(ImageError::Parse("missing JPEG header".into()));
    }
    if width * height > 4_000_000 {
        return Err(ImageError::Parse("JPEG too large".into()));
    }
    let max_h = components.iter().map(|c| c.h).max().unwrap_or(1);
    let max_v = components.iter().map(|c| c.v).max().unwrap_or(1);
    let mcu_cols = (width + 8 * max_h - 1) / (8 * max_h);
    let mcu_rows = (height + 8 * max_v - 1) / (8 * max_v);
    for component in &mut components {
        component.blocks_x = mcu_cols * component.h;
        component.blocks_y = mcu_rows * component.v;
        let samples = component.blocks_x.checked_mul(component.blocks_y)
            .and_then(|n| n.checked_mul(64))
            .ok_or_else(|| ImageError::Parse("JPEG plane too large".into()))?;
        component.samples = vec![0.0; samples];
    }

    let mut reader = BitReader::new(&data[pos..]);
    let mut mcu_index = 0usize;
    let mut restart_index = 0u8;
    for my in 0..mcu_rows {
        for mx in 0..mcu_cols {
            if restart_interval > 0 && mcu_index > 0 && mcu_index % restart_interval == 0 {
                reader.skip_restart(0xd0 + restart_index % 8)?;
                restart_index = restart_index.wrapping_add(1);
                for component in &mut components { component.dc = 0; }
            }
            for &(component_idx, dc_id, ac_id) in &scan_components {
                let dc_table = dc_tables.get(dc_id)
                    .ok_or_else(|| ImageError::Parse("missing DC table".into()))?;
                let ac_table = ac_tables.get(ac_id)
                    .ok_or_else(|| ImageError::Parse("missing AC table".into()))?;
                let quant = &quant_tables[components[component_idx].quant];
                let comp_h = components[component_idx].h;
                let comp_v = components[component_idx].v;
                for by in 0..comp_v {
                    for bx in 0..comp_h {
                        let block = decode_block(&mut reader, &mut components[component_idx].dc,
                            quant, dc_table, ac_table)?;
                        let plane_x = mx * comp_h + bx;
                        let plane_y = my * comp_v + by;
                        let stride = components[component_idx].blocks_x * 8;
                        for y in 0..8 {
                            let row = (plane_y * 8 + y) * stride + plane_x * 8;
                            let target = &mut components[component_idx].samples[row..row + 8];
                            target.copy_from_slice(&block[y * 8..y * 8 + 8]);
                        }
                    }
                }
            }
            mcu_index += 1;
        }
    }

    // Chroma upsampling maps are computed once per component, not once per
    // pixel. The old inner loop did two integer divisions for every channel
    // of every output pixel.
    let maps: Vec<PlaneMap> = components.iter().map(|c| {
        let cols = c.blocks_x * 8;
        let rows = c.blocks_y * 8;
        PlaneMap {
            x: (0..width).map(|px| (px * c.h / max_h).min(cols.saturating_sub(1))).collect(),
            y: (0..height).map(|py| (py * c.v / max_v).min(rows.saturating_sub(1))).collect(),
        }
    }).collect();

    let mut image = Image::new(width, height);
    let count = components.len();
    for y in 0..height {
        let mut base = [0usize; 4];
        for (i, component) in components.iter().enumerate() {
            base[i] = maps[i].y[y] * (component.blocks_x * 8);
        }
        let row = y * width * 4;
        match count {
            4 => {
                for x in 0..width {
                    let c = components[0].samples[base[0] + maps[0].x[x]];
                    let m = components[1].samples[base[1] + maps[1].x[x]];
                    let yv = components[2].samples[base[2] + maps[2].x[x]];
                    let k = components[3].samples[base[3] + maps[3].x[x]];
                    let at = row + x * 4;
                    image.data[at..at + 4].copy_from_slice(&[
                        (255.0 - c.min(255.0)) as u8,
                        (255.0 - m.min(255.0)) as u8,
                        (255.0 - yv.min(255.0)) as u8,
                        (255.0 - k.min(255.0)) as u8,
                    ]);
                }
            }
            3 => {
                for x in 0..width {
                    let y_value = components[0].samples[base[0] + maps[0].x[x]];
                    let cb = components[1].samples[base[1] + maps[1].x[x]] - 128.0;
                    let cr = components[2].samples[base[2] + maps[2].x[x]] - 128.0;
                    let at = row + x * 4;
                    image.data[at..at + 4].copy_from_slice(&[
                        (y_value + 1.402 * cr).round().clamp(0.0, 255.0) as u8,
                        (y_value - 0.344136 * cb - 0.714136 * cr).round().clamp(0.0, 255.0) as u8,
                        (y_value + 1.772 * cb).round().clamp(0.0, 255.0) as u8,
                        255,
                    ]);
                }
            }
            _ => {
                for x in 0..width {
                    let g = components[0].samples[base[0] + maps[0].x[x]].round().clamp(0.0, 255.0) as u8;
                    let at = row + x * 4;
                    image.data[at..at + 4].copy_from_slice(&[g, g, g, 255]);
                }
            }
        }
    }
    Ok(image)
}
