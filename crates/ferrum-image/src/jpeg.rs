//! Baseline sequential JPEG decoder: JFIF, 8-bit, Huffman, no progressive.

use crate::{Image, ImageError};

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5,
    12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct Huffman {
    codes: Vec<(u16, u8, u8)>,
}

impl Huffman {
    fn from_counts(counts: &[u8; 16], symbols: &[u8]) -> Result<Self, ImageError> {
        let mut codes = Vec::with_capacity(symbols.len());
        let mut code = 0u16;
        let mut index = 0usize;
        for len in 1..=16usize {
            for _ in 0..counts[len - 1] {
                let symbol = *symbols.get(index)
                    .ok_or_else(|| ImageError::Parse("short DHT".into()))?;
                codes.push((code, len as u8, symbol));
                index += 1;
                code += 1;
            }
            code <<= 1;
        }
        Ok(Self { codes })
    }

    fn decode(&self, reader: &mut BitReader) -> Result<u8, ImageError> {
        let mut code = 0u16;
        for len in 1..=16u8 {
            code = (code << 1) | reader.bit()? as u16;
            if let Some((_, _, symbol)) = self.codes.iter()
                .find(|(c, l, _)| *l == len && *c == code) {
                return Ok(*symbol);
            }
        }
        Err(ImageError::Parse("bad Huffman code".into()))
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    current: u8,
    bits_left: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self { Self { data, pos: 0, current: 0, bits_left: 0 } }

    fn next_byte(&mut self) -> Result<u8, ImageError> {
        let byte = *self.data.get(self.pos)
            .ok_or_else(|| ImageError::Parse("truncated JPEG scan".into()))?;
        self.pos += 1;
        if byte == 0xff {
            let next = *self.data.get(self.pos)
                .ok_or_else(|| ImageError::Parse("truncated JPEG marker".into()))?;
            if next != 0x00 {
                return Err(ImageError::Parse("unexpected marker in scan".into()));
            }
            self.pos += 1;
        }
        Ok(byte)
    }

    fn bit(&mut self) -> Result<u8, ImageError> {
        if self.bits_left == 0 {
            self.current = self.next_byte()?;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Ok((self.current >> self.bits_left) & 1)
    }

    fn bits(&mut self, count: u8) -> Result<u16, ImageError> {
        let mut value = 0u16;
        for _ in 0..count { value = (value << 1) | self.bit()? as u16; }
        Ok(value)
    }

    fn align(&mut self) { self.bits_left = 0; }

    fn skip_restart(&mut self, expected: u8) -> Result<(), ImageError> {
        self.align();
        loop {
            let byte = *self.data.get(self.pos)
                .ok_or_else(|| ImageError::Parse("missing restart marker".into()))?;
            self.pos += 1;
            if byte == 0xff {
                let marker = *self.data.get(self.pos)
                    .ok_or_else(|| ImageError::Parse("truncated restart".into()))?;
                self.pos += 1;
                if marker == expected { return Ok(()); }
            }
        }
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
    dc: i32,
    blocks_x: usize,
    blocks_y: usize,
    samples: Vec<f32>,
}

fn cos_table() -> &'static [[f64; 8]; 8] {
    static TABLE: std::sync::OnceLock<[[f64; 8]; 8]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [[0.0f64; 8]; 8];
        for u in 0..8 {
            for x in 0..8 {
                let scale = if u == 0 { 1.0 / 2.0f64.sqrt() } else { 1.0 };
                table[u][x] = ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos() * scale;
            }
        }
        table
    })
}

fn idct(block: &[f32; 64]) -> [f32; 64] {
    let cos = cos_table();
    let mut temp = [0.0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f64;
            for u in 0..8 { sum += block[y * 8 + u] as f64 * cos[u][x]; }
            temp[y * 8 + x] = sum as f32;
        }
    }
    let mut out = [0.0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f64;
            for v in 0..8 { sum += temp[v * 8 + x] as f64 * cos[v][y]; }
            out[y * 8 + x] = (sum / 4.0) as f32 + 128.0;
        }
    }
    out
}

fn decode_block(
    reader: &mut BitReader, dc: &mut i32, quant: &[u16; 64],
    dc_table: &Huffman, ac_table: &Huffman,
) -> Result<[f32; 64], ImageError> {
    let mut block = [0.0f32; 64];
    let category = dc_table.decode(reader)?;
    if category > 16 { return Err(ImageError::Parse("bad DC category".into())); }
    *dc += extend(reader.bits(category)?, category);
    block[0] = *dc as f32 * quant[0] as f32;

    let mut k = 1usize;
    while k < 64 {
        let symbol = ac_table.decode(reader)?;
        if symbol == 0 { break; }
        if symbol == 0xf0 { k += 16; continue; }
        let run = (symbol >> 4) as usize;
        let size = symbol & 0x0f;
        if size == 0 || k + run >= 64 { return Err(ImageError::Parse("bad AC symbol".into())); }
        k += run;
        let value = extend(reader.bits(size)?, size);
        let index = ZIGZAG[k];
        if index >= 64 { return Err(ImageError::Parse("bad zigzag index".into())); }
        block[index] = value as f32 * quant[index] as f32;
        k += 1;
    }
    Ok(idct(&block))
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
                    if id >= quant_tables.len() || at + 1 + 64 * (precision as usize + 1) > body.len() {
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
                if body.len() < 6 || body[0] != 8 { return Err(ImageError::Unsupported("JPEG: need 8-bit baseline".into())); }
                height = u16::from_be_bytes([body[1], body[2]]) as usize;
                width = u16::from_be_bytes([body[3], body[4]]) as usize;
                let count = body[5] as usize;
                if body.len() < 6 + count * 3 { return Err(ImageError::Parse("bad SOF0".into())); }
                components.clear();
                for i in 0..count {
                    let at = 6 + i * 3;
                    let h = (body[at + 1] >> 4) as usize;
                    let v = (body[at + 1] & 0x0f) as usize;
                    if h == 0 || v == 0 || h > 4 || v > 4 {
                        return Err(ImageError::Unsupported("JPEG sampling".into()));
                    }
                    components.push(Component {
                        id: body[at], h, v, quant: body[at + 2] as usize,
                        dc: 0,
                        blocks_x: 0, blocks_y: 0, samples: Vec::new(),
                    });
                }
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
                if body.len() < 1 + count * 2 + 3 { return Err(ImageError::Parse("bad SOS".into())); }
                scan_components.clear();
                for i in 0..count {
                    let at = 1 + i * 2;
                    let id = body[at];
                    let table_spec = body[at + 1];
                    let Some(component) = components.iter().position(|c| c.id == id) else {
                        return Err(ImageError::Parse("unknown scan component".into()));
                    };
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
        component.samples = vec![0.0; component.blocks_x * component.blocks_y * 64];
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
                let quant = &quant_tables[components[component_idx].quant.min(3)];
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

    let mut image = Image::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let sample = |component: &Component| -> f32 {
                let sx = x * component.h / max_h;
                let sy = y * component.v / max_v;
                let stride = component.blocks_x * 8;
                component.samples[sy * stride + sx]
            };
            let pixel = if components.len() == 4 {
                let c = sample(&components[0]);
                let m = sample(&components[1]);
                let y = sample(&components[2]);
                let k = sample(&components[3]);
                [
                    (255.0 - c.min(255.0)) as u8,
                    (255.0 - m.min(255.0)) as u8,
                    (255.0 - y.min(255.0)) as u8,
                    (255.0 - k.min(255.0)) as u8,
                ]
            } else if components.len() >= 3 {
                let y_value = sample(&components[0]);
                let cb = sample(&components[1]) - 128.0;
                let cr = sample(&components[2]) - 128.0;
                [
                    (y_value + 1.402 * cr).round().clamp(0.0, 255.0) as u8,
                    (y_value - 0.344136 * cb - 0.714136 * cr).round().clamp(0.0, 255.0) as u8,
                    (y_value + 1.772 * cb).round().clamp(0.0, 255.0) as u8,
                    255,
                ]
            } else {
                let g = sample(&components[0]).round().clamp(0.0, 255.0) as u8;
                [g, g, g, 255]
            };
            image.set(x, y, pixel);
        }
    }
    Ok(image)
}
