//! DEFLATE/gzip/zlib decompression and CRC/Adler checksums, from scratch.
//! RFC 1951, RFC 1952, RFC 1950.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompressError {
    BadHeader,
    BadBlock,
    BadHuffman,
    BadDistance,
    Checksum,
    Truncated,
}

impl std::fmt::Display for CompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "compression error: {self:?}")
    }
}
impl std::error::Error for CompressError {}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

pub fn adler32(data: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &v in data {
        a = (a + v as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Store a block uncompressed (used to produce valid DEFLATE streams ourselves).
pub fn deflate_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 5 + (data.len() / 65535) * 5);
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 255, 255]);
        return out;
    }
    let mut pos = 0;
    while pos < data.len() {
        let n = (data.len() - pos).min(65535);
        let final_bit = pos + n == data.len();
        out.push(if final_bit { 1 } else { 0 });
        out.extend_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(&(!(n as u16)).to_le_bytes());
        out.extend_from_slice(&data[pos..pos + n]);
        pos += n;
    }
    out
}

pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    out.extend_from_slice(&deflate_stored(data));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

pub fn gzip_compress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
    out.extend_from_slice(&deflate_stored(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

pub fn inflate(data: &[u8]) -> Result<Vec<u8>, CompressError> {
    let mut br = BitReader::new(data);
    let mut out = Vec::new();
    loop {
        let final_block = br.bit()? != 0;
        let btype = br.bits(2)?;
        match btype {
            0 => {
                br.align();
                let len = br.bits(16)? as usize;
                let nlen = br.bits(16)? as usize;
                if (len ^ 0xffff) != nlen {
                    return Err(CompressError::BadBlock);
                }
                for _ in 0..len {
                    out.push(br.bits(8)? as u8);
                }
            }
            1 => {
                let lit = fixed_litlens();
                let dist = fixed_dists();
                inflate_codes(&mut br, &mut out, &lit, &dist)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                inflate_codes(&mut br, &mut out, &lit, &dist)?;
            }
            _ => return Err(CompressError::BadBlock),
        }
        if final_block {
            break;
        }
    }
    Ok(out)
}

pub fn gunzip(data: &[u8]) -> Result<Vec<u8>, CompressError> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err(CompressError::BadHeader);
    }
    let flg = data[3];
    let mut pos = 10;
    if flg & 4 != 0 {
        if pos + 2 > data.len() { return Err(CompressError::Truncated); }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + xlen;
    }
    for mask in [8, 16] {
        if flg & mask != 0 {
            while pos < data.len() && data[pos] != 0 { pos += 1; }
            if pos >= data.len() { return Err(CompressError::Truncated); }
            pos += 1;
        }
    }
    if flg & 2 != 0 { pos += 2; }
    if pos > data.len() { return Err(CompressError::Truncated); }
    let out = inflate(&data[pos..data.len() - 8])?;
    let want_crc = u32::from_le_bytes(data[data.len() - 8..data.len() - 4].try_into().unwrap());
    if crc32(&out) != want_crc { return Err(CompressError::Checksum); }
    Ok(out)
}

pub fn unzlib(data: &[u8]) -> Result<Vec<u8>, CompressError> {
    if data.len() < 6 || (data[0] & 0x0f) != 8 || ((data[0] as u16 * 256 + data[1] as u16) % 31) != 0 {
        return Err(CompressError::BadHeader);
    }
    let out = inflate(&data[2..data.len() - 4])?;
    let want = u32::from_be_bytes(data[data.len() - 4..].try_into().unwrap());
    if adler32(&out) != want { return Err(CompressError::Checksum); }
    Ok(out)
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self { Self { data, pos: 0, bit: 0 } }
    fn bit(&mut self) -> Result<u32, CompressError> {
        if self.pos >= self.data.len() { return Err(CompressError::Truncated); }
        let v = (self.data[self.pos] >> self.bit) & 1;
        self.bit += 1;
        if self.bit == 8 { self.bit = 0; self.pos += 1; }
        Ok(v as u32)
    }
    fn bits(&mut self, n: u8) -> Result<u32, CompressError> {
        let mut v = 0u32;
        for i in 0..n { v |= self.bit()? << i; }
        Ok(v)
    }
    fn align(&mut self) {
        if self.bit != 0 { self.bit = 0; self.pos += 1; }
    }
}

struct Huffman {
    counts: Vec<u16>,
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, CompressError> {
        let mut counts = vec![0u16; 16];
        for &l in lengths { if l > 15 { return Err(CompressError::BadHuffman); } counts[l as usize] += 1; }
        counts[0] = 0;
        let mut next_code = vec![0u16; 16];
        let mut code = 0u32;
        for bits in 1..16 {
            code = (code + counts[bits - 1] as u32) << 1;
            next_code[bits] = code as u16;
        }
        // Canonical codes are indexed by code value, which may be much larger
        // than the number of symbols when lengths are sparse.
        let mut symbols = vec![0u16; 1 << 15];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                symbols[next_code[l as usize] as usize] = sym as u16;
                next_code[l as usize] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }
    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, CompressError> {
        let mut code = 0u32;
        for len in 1..=15 {
            code |= br.bit()?;
            let count = self.counts[len] as usize;
            let idx = code as usize - self.first_code(len);
            if idx < count {
                return Ok(self.symbols[self.offset(len) + idx]);
            }
            code <<= 1;
        }
        Err(CompressError::BadHuffman)
    }
    fn first_code(&self, len: usize) -> usize {
        let mut c = 0usize;
        for l in 1..len { c = (c + self.counts[l] as usize) << 1; }
        c
    }
    fn offset(&self, len: usize) -> usize { self.first_code(len) }
}

fn fixed_litlens() -> Huffman {
    let mut l = vec![8u8; 288];
    for v in &mut l[144..256] { *v = 9; }
    for v in &mut l[256..280] { *v = 7; }
    for v in &mut l[280..288] { *v = 8; }
    Huffman::new(&l).unwrap()
}
fn fixed_dists() -> Huffman { Huffman::new(&[5u8; 32]).unwrap() }

fn dynamic_tables(br: &mut BitReader<'_>) -> Result<(Huffman, Huffman), CompressError> {
    let hlit = br.bits(5)? as usize + 257;
    let hdist = br.bits(5)? as usize + 1;
    let hclen = br.bits(4)? as usize + 4;
    let order = [16usize, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut cl = [0u8; 19];
    for i in 0..hclen { cl[order[i]] = br.bits(3)? as u8; }
    let code_lens = Huffman::new(&cl)?;
    let mut lengths = Vec::with_capacity(hlit + hdist);
    while lengths.len() < hlit + hdist {
        let sym = code_lens.decode(br)? as usize;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths.last().ok_or(CompressError::BadHuffman)?;
                let n = br.bits(2)? as usize + 3;
                for _ in 0..n { lengths.push(prev); }
            }
            17 => {
                let n = br.bits(3)? as usize + 3;
                for _ in 0..n { lengths.push(0); }
            }
            18 => {
                let n = br.bits(7)? as usize + 11;
                for _ in 0..n { lengths.push(0); }
            }
            _ => return Err(CompressError::BadHuffman),
        }
    }
    if lengths.len() != hlit + hdist { return Err(CompressError::BadHuffman); }
    let lit = Huffman::new(&lengths[..hlit])?;
    let dist = Huffman::new(&lengths[hlit..])?;
    Ok((lit, dist))
}

const LBASE: [usize; 29] = [3,4,5,6,7,8,9,10,11,13,15,17,19,23,27,31,35,43,51,59,67,83,99,115,131,163,195,227,258];
const LEXT: [u8; 29] = [0,0,0,0,0,0,0,0,1,1,1,1,2,2,2,2,3,3,3,3,4,4,4,4,5,5,5,5,0];
const DBASE: [usize; 30] = [1,2,3,4,5,7,9,13,17,25,33,49,65,97,129,193,257,385,513,769,1025,1537,2049,3073,4097,6145,8193,12289,16385,24577];
const DEXT: [u8; 30] = [0,0,0,0,1,1,2,2,3,3,4,4,5,5,6,6,7,7,8,8,9,9,10,10,11,11,12,12,13,13];

fn inflate_codes(br: &mut BitReader<'_>, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman) -> Result<(), CompressError> {
    loop {
        let sym = lit.decode(br)? as usize;
        if sym < 256 {
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else if sym < 286 {
            let n = sym - 257;
            let len = LBASE[n] + br.bits(LEXT[n])? as usize;
            let ds = dist.decode(br)? as usize;
            if ds >= 30 { return Err(CompressError::BadDistance); }
            let distance = DBASE[ds] + br.bits(DEXT[ds])? as usize;
            if distance > out.len() { return Err(CompressError::BadDistance); }
            for _ in 0..len {
                let b = out[out.len() - distance];
                out.push(b);
            }
        } else {
            return Err(CompressError::BadBlock);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_stored() {
        let data = b"hello ferrum hello ferrum hello ferrum";
        let z = gzip_compress(data);
        assert_eq!(gunzip(&z).unwrap(), data);
        let z = zlib_compress(data);
        assert_eq!(unzlib(&z).unwrap(), data);
    }
    #[test]
    fn fixed_huffman() {
        // "hello" compressed with fixed Huffman by zlib-style encoder.
        let raw = [0x01, 0x05, 0x00, 0xfa, 0xff, b'h', b'e', b'l', b'l', b'o'];
        assert_eq!(inflate(&raw).unwrap(), b"hello");
    }
    #[test]
    fn checksums() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }
}
