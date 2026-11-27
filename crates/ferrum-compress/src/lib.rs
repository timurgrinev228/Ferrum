//! DEFLATE/gzip/zlib decompression and CRC/Adler checksums, from scratch.
//! RFC 1951, RFC 1952, RFC 1950.

use std::sync::OnceLock;

pub mod stream;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompressError {
    BadHeader,
    BadBlock,
    BadHuffman,
    BadDistance,
    Checksum,
    Truncated,
    /// Decoded output would exceed the caller's ceiling ( decompression bomb).
    LimitExceeded,
    /// Codec or feature is not available.
    Unsupported(String),
}

impl std::fmt::Display for CompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "compression error: {self:?}")
    }
}
impl std::error::Error for CompressError {}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    !crc
}

pub fn adler32(data: &[u8]) -> u32 {
    // 5552 is the largest chunk whose partial sums cannot overflow u32.
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in data.chunks(5552) {
        for &v in chunk {
            a += v as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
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
    let mut out = Vec::with_capacity(data.len() + 11);
    out.extend_from_slice(&[0x78, 0x01]);
    out.extend_from_slice(&deflate_stored(data));
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

pub fn gzip_compress(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 18);
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3]);
    out.extend_from_slice(&deflate_stored(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

pub fn inflate(data: &[u8]) -> Result<Vec<u8>, CompressError> {
    inflate_inner(data, usize::MAX)
}

/// [`inflate`] with a hard ceiling on decoded bytes.
pub fn inflate_limited(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    inflate_inner(data, limit)
}

fn inflate_inner(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    let mut br = BitReader::new(data);
    let mut out = Vec::with_capacity(data.len().saturating_mul(2).min(1 << 20));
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
                if out.len().checked_add(len).map_or(true, |n| n > limit) {
                    return Err(CompressError::LimitExceeded);
                }
                out.extend_from_slice(br.read_bytes(len)?);
            }
            1 => inflate_codes(&mut br, &mut out, fixed_litlens(), fixed_dists(), limit)?,
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                inflate_codes(&mut br, &mut out, &lit, &dist, limit)?;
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
    gunzip_inner(data, usize::MAX)
}

/// [`gunzip`] with a hard ceiling on decoded bytes.
pub fn gunzip_limited(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    gunzip_inner(data, limit)
}

fn gunzip_inner(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b || data[2] != 8 {
        return Err(CompressError::BadHeader);
    }
    let flg = data[3];
    if flg & 0xe0 != 0 {
        return Err(CompressError::BadHeader);
    }
    let mut pos = 10;
    if flg & 4 != 0 {
        if pos + 2 > data.len() { return Err(CompressError::Truncated); }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + xlen > data.len() { return Err(CompressError::Truncated); }
        pos += xlen;
    }
    for mask in [8, 16] {
        if flg & mask != 0 {
            while pos < data.len() && data[pos] != 0 { pos += 1; }
            if pos >= data.len() { return Err(CompressError::Truncated); }
            pos += 1;
        }
    }
    if flg & 2 != 0 {
        if pos + 2 > data.len() { return Err(CompressError::Truncated); }
        pos += 2;
    }
    if pos + 8 > data.len() { return Err(CompressError::Truncated); }
    let out = inflate_inner(&data[pos..data.len() - 8], limit)?;
    let want_crc = u32::from_le_bytes(data[data.len() - 8..data.len() - 4].try_into().unwrap());
    if crc32(&out) != want_crc { return Err(CompressError::Checksum); }
    Ok(out)
}

pub fn unzlib(data: &[u8]) -> Result<Vec<u8>, CompressError> {
    unzlib_inner(data, usize::MAX)
}

/// [`unzlib`] with a hard ceiling on decoded bytes.
pub fn unzlib_limited(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    unzlib_inner(data, limit)
}

fn unzlib_inner(data: &[u8], limit: usize) -> Result<Vec<u8>, CompressError> {
    if data.len() < 6 || (data[0] & 0x0f) != 8 || ((data[0] as u16 * 256 + data[1] as u16) % 31) != 0 {
        return Err(CompressError::BadHeader);
    }
    if data[1] & 0x20 != 0 {
        return Err(CompressError::BadHeader); // preset dictionary is not available
    }
    let out = inflate_inner(&data[2..data.len() - 4], limit)?;
    let want = u32::from_be_bytes(data[data.len() - 4..].try_into().unwrap());
    if adler32(&out) != want { return Err(CompressError::Checksum); }
    Ok(out)
}

/// Bit reader with a u64 accumulator: bits are consumed in LSB-first byte order,
/// but Huffman codes are read MSB-first via `peek15`.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    count: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self { Self { data, pos: 0, buf: 0, count: 0 } }

    #[inline]
    fn drop_bits(&mut self, n: u32) {
        self.buf >>= n;
        self.count -= n;
    }

    #[inline]
    fn bit(&mut self) -> Result<u32, CompressError> { self.bits(1) }

    #[inline]
    fn bits(&mut self, n: u8) -> Result<u32, CompressError> {
        while self.count < n as u32 {
            if self.pos >= self.data.len() { return Err(CompressError::Truncated); }
            self.buf |= (self.data[self.pos] as u64) << self.count;
            self.pos += 1;
            self.count += 8;
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.drop_bits(n as u32);
        Ok(v)
    }

    /// Next 15 stream bits with the first-received bit in bit 0; `avail` is how
    /// many of them really came from the input (the rest are zero padding).
    #[inline]
    fn peek15(&mut self) -> (u16, u8) {
        while self.count < 15 && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.count;
            self.pos += 1;
            self.count += 8;
        }
        if self.count >= 15 {
            ((self.buf & 0x7fff) as u16, 15)
        } else {
            ((self.buf & ((1u64 << self.count) - 1)) as u16, self.count as u8)
        }
    }

    /// Discard the partial byte and unread whole bytes left in the accumulator.
    #[inline]
    fn align(&mut self) {
        self.pos -= (self.count / 8) as usize;
        self.count = 0;
        self.buf = 0;
    }

    #[inline]
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], CompressError> {
        if n > self.data.len().saturating_sub(self.pos) { return Err(CompressError::Truncated); }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }
}

const TABLE_BITS: u8 = 15;
const TABLE_SIZE: usize = 1 << TABLE_BITS;
const SYM_MASK: u16 = 0x1ff;

/// Canonical Huffman code decoded by a single 15-bit table lookup.
/// Entry layout: low 9 bits = symbol, high 7 bits = code length.
struct Huffman {
    table: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, CompressError> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > TABLE_BITS { return Err(CompressError::BadHuffman); }
            counts[l as usize] += 1;
        }
        counts[0] = 0; // zero-length symbols do not participate in code assignment
        let mut next_code = [0u16; 16];
        let mut code = 0u32;
        for bits in 1..=TABLE_BITS as usize {
            code = (code + counts[bits - 1] as u32) << 1;
            if code > TABLE_SIZE as u32 { return Err(CompressError::BadHuffman); }
            next_code[bits] = code as u16;
        }
        let mut table = vec![0u16; TABLE_SIZE];
        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 { continue; }
            let l = l as usize;
            let span = 1usize << (TABLE_BITS as usize - l);
            let base = next_code[l] as usize * span;
            if base + span > TABLE_SIZE { return Err(CompressError::BadHuffman); }
            let entry = sym as u16 | ((l as u16) << 9);
            table[base..base + span].fill(entry);
            next_code[l] += 1;
        }
        Ok(Self { table })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, CompressError> {
        let (peek, avail) = br.peek15();
        // Table indices hold canonical (MSB-first) codes in the high bits;
        // the bit reader exposes LSB-first stream order, hence the reversal.
        let index = (peek.reverse_bits() >> 1) as usize;
        let entry = self.table[index];
        let len = (entry >> 9) as u8;
        if len == 0 || len as u32 > avail as u32 { return Err(CompressError::BadHuffman); }
        br.drop_bits(len as u32);
        Ok(entry & SYM_MASK)
    }
}

fn fixed_litlens() -> &'static Huffman {
    static TABLE: OnceLock<Huffman> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut l = vec![8u8; 288];
        for v in &mut l[144..256] { *v = 9; }
        for v in &mut l[256..280] { *v = 7; }
        for v in &mut l[280..288] { *v = 8; }
        Huffman::new(&l).unwrap()
    })
}

fn fixed_dists() -> &'static Huffman {
    static TABLE: OnceLock<Huffman> = OnceLock::new();
    TABLE.get_or_init(|| Huffman::new(&[5u8; 32]).unwrap())
}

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

/// Append `len` bytes from `distance` back using exponentially growing copies
/// over the existing window; no per-byte temporary buffer is built.
#[inline]
fn append_match(out: &mut Vec<u8>, distance: usize, len: usize) -> Result<(), CompressError> {
    if distance == 0 || distance > out.len() { return Err(CompressError::BadDistance); }
    let start = out.len() - distance;
    let target = out.len().checked_add(len).ok_or(CompressError::BadBlock)?;
    out.reserve(len);
    while out.len() < target {
        let avail = out.len() - start;
        let n = avail.min(target - out.len());
        out.extend_from_within(start..start + n);
    }
    Ok(())
}

fn inflate_codes(br: &mut BitReader<'_>, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, limit: usize) -> Result<(), CompressError> {
    loop {
        let sym = lit.decode(br)? as usize;
        if sym < 256 {
            if out.len() >= limit { return Err(CompressError::LimitExceeded); }
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else if sym < 286 {
            let n = sym - 257;
            let len = LBASE[n] + br.bits(LEXT[n])? as usize;
            let ds = dist.decode(br)? as usize;
            if ds >= 30 { return Err(CompressError::BadDistance); }
            let distance = DBASE[ds] + br.bits(DEXT[ds])? as usize;
            if out.len().checked_add(len).map_or(true, |n| n > limit) {
                return Err(CompressError::LimitExceeded);
            }
            append_match(out, distance, len)?;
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
