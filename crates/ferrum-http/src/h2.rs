//! HTTP/2: framing, HPACK, multiplexed streams and flow control.
//!
//! Self-contained module: it uses only `std` and has no `crate::` paths, so it
//! can be included from integration tests with `#[path = "../src/h2.rs"]` and
//! later wired into `ferrum-http` with `mod h2;`.
//!
//! ALPN for `h2` is negotiated by `ferrum-tls` (owned by another agent); this
//! module only exposes [`ALPN_H2`] and [`select_h2_alpn`] for that handshake.
#![allow(dead_code)]

use std::array;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::io::{self, Cursor, Read, Write};
use std::sync::OnceLock;

pub const CLIENT_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
pub const ALPN_H2: &[u8] = b"h2";
pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16_384;
pub const MAX_FRAME_SIZE: u32 = 0x00ff_ffff;
pub const MAX_WINDOW: i64 = 0x7fff_ffff;

pub const FRAME_DATA: u8 = 0x0;
pub const FRAME_HEADERS: u8 = 0x1;
pub const FRAME_PRIORITY: u8 = 0x2;
pub const FRAME_RST_STREAM: u8 = 0x3;
pub const FRAME_SETTINGS: u8 = 0x4;
pub const FRAME_PUSH_PROMISE: u8 = 0x5;
pub const FRAME_PING: u8 = 0x6;
pub const FRAME_GOAWAY: u8 = 0x7;
pub const FRAME_WINDOW_UPDATE: u8 = 0x8;
pub const FRAME_CONTINUATION: u8 = 0x9;

pub const FLAG_END_STREAM: u8 = 0x01;
pub const FLAG_ACK: u8 = 0x01;
pub const FLAG_END_HEADERS: u8 = 0x04;
pub const FLAG_PADDED: u8 = 0x08;
pub const FLAG_PRIORITY: u8 = 0x20;

pub const SETTING_HEADER_TABLE_SIZE: u16 = 0x1;
pub const SETTING_ENABLE_PUSH: u16 = 0x2;
pub const SETTING_MAX_CONCURRENT_STREAMS: u16 = 0x3;
pub const SETTING_INITIAL_WINDOW_SIZE: u16 = 0x4;
pub const SETTING_MAX_FRAME_SIZE: u16 = 0x5;
pub const SETTING_MAX_HEADER_LIST_SIZE: u16 = 0x6;

/// Pick `h2` from the ALPN list supplied by the TLS layer.
pub fn select_h2_alpn<'a>(offered: &'a [&'a [u8]]) -> Option<&'a [u8]> {
    offered.iter().copied().find(|p| *p == &ALPN_H2[..])
}

#[derive(Debug)]
pub enum H2Error {
    Io(io::Error),
    Protocol(String),
    Hpack(String),
    FlowControl(String),
    Closed(u32),
    GoAway { last_stream_id: u32, error_code: u32 },
}
impl From<io::Error> for H2Error {
    fn from(e: io::Error) -> Self { Self::Io(e) }
}
impl fmt::Display for H2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "h2 io: {e}"),
            Self::Protocol(s) | Self::Hpack(s) | Self::FlowControl(s) => write!(f, "h2 {s}"),
            Self::Closed(id) => write!(f, "h2 stream {id} closed"),
            Self::GoAway { last_stream_id, error_code } => {
                write!(f, "h2 goaway last={last_stream_id} error={error_code}")
            }
        }
    }
}
impl std::error::Error for H2Error {}

pub type H2Result<T> = Result<T, H2Error>;

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub ty: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}
impl Frame {
    pub fn new(ty: u8, flags: u8, stream_id: u32, payload: Vec<u8>) -> Self {
        Self { ty, flags, stream_id: stream_id & 0x7fff_ffff, payload }
    }
    pub fn encode_checked(&self) -> H2Result<Vec<u8>> {
        if self.payload.len() > MAX_FRAME_SIZE as usize {
            return Err(H2Error::Protocol("frame too large".into()));
        }
        let len = self.payload.len();
        let mut out = Vec::with_capacity(9 + len);
        out.extend_from_slice(&[
            (len >> 16) as u8, (len >> 8) as u8, len as u8,
            self.ty, self.flags,
            (self.stream_id >> 24) as u8,
            (self.stream_id >> 16) as u8,
            (self.stream_id >> 8) as u8,
            self.stream_id as u8,
        ]);
        out.extend_from_slice(&self.payload);
        Ok(out)
    }
    pub fn encode(&self) -> Vec<u8> {
        self.encode_checked().expect("frame payload exceeds 2^24-1 bytes")
    }
    /// Parse one complete frame from a byte slice. Returns the frame and the
    /// number of bytes consumed.
    pub fn parse(bytes: &[u8]) -> H2Result<(Self, usize)> {
        if bytes.len() < 9 { return Err(H2Error::Protocol("short frame header".into())); }
        let len = ((bytes[0] as usize) << 16) | ((bytes[1] as usize) << 8) | bytes[2] as usize;
        if len > MAX_FRAME_SIZE as usize { return Err(H2Error::Protocol("frame too large".into())); }
        let total = 9 + len;
        if bytes.len() < total { return Err(H2Error::Protocol("truncated frame".into())); }
        let stream_id = u32::from_be_bytes([bytes[5] & 0x7f, bytes[6], bytes[7], bytes[8]]);
        Ok((Self::new(bytes[3], bytes[4], stream_id, bytes[9..total].to_vec()), total))
    }
    pub fn from_bytes(bytes: &[u8]) -> H2Result<Self> { Ok(Self::parse(bytes)?.0) }
    /// Read one frame from any `Read` (TCP socket, TLS stream, recorded buffer).
    pub fn read<R: Read>(r: &mut R) -> H2Result<Self> {
        let mut head = [0u8; 9];
        r.read_exact(&mut head)?;
        let len = ((head[0] as usize) << 16) | ((head[1] as usize) << 8) | head[2] as usize;
        if len > MAX_FRAME_SIZE as usize { return Err(H2Error::Protocol("frame too large".into())); }
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload)?;
        Ok(Self::new(head[3], head[4], u32::from_be_bytes([head[5] & 0x7f, head[6], head[7], head[8]]), payload))
    }
}

/// In-memory transport: reads recorded bytes, collects everything written.
#[derive(Debug)]
pub struct MemoryTransport {
    input: Cursor<Vec<u8>>,
    pub written: Vec<u8>,
}
impl MemoryTransport {
    pub fn new(input: Vec<u8>) -> Self { Self { input: Cursor::new(input), written: Vec::new() } }
    pub fn written(&self) -> &[u8] { &self.written }
    pub fn take_written(&mut self) -> Vec<u8> { std::mem::take(&mut self.written) }
}
impl Read for MemoryTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> { self.input.read(buf) }
}
impl Write for MemoryTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> { self.written.extend_from_slice(buf); Ok(buf.len()) }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

pub fn parse_u32(payload: &[u8]) -> H2Result<u32> {
    if payload.len() < 4 { return Err(H2Error::Protocol("short u32 payload".into())); }
    Ok(u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]))
}

// ---------------------------------------------------------------------------
// SETTINGS
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub header_table_size: u32,
    pub enable_push: bool,
    pub max_concurrent_streams: u32,
    pub initial_window_size: u32,
    pub max_frame_size: u32,
    pub max_header_list_size: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            header_table_size: 4096,
            enable_push: true,
            max_concurrent_streams: 0,
            initial_window_size: 65_535,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            max_header_list_size: 0,
        }
    }
}
impl Settings {
    pub fn validate(&self) -> H2Result<()> {
        if self.initial_window_size > MAX_WINDOW as u32 {
            return Err(H2Error::Protocol("initial window too large".into()));
        }
        if !(DEFAULT_MAX_FRAME_SIZE..=MAX_FRAME_SIZE).contains(&self.max_frame_size) {
            return Err(H2Error::Protocol("invalid max frame size".into()));
        }
        Ok(())
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(36);
        for (id, value) in [
            (SETTING_HEADER_TABLE_SIZE, self.header_table_size),
            (SETTING_ENABLE_PUSH, u32::from(self.enable_push)),
            (SETTING_MAX_CONCURRENT_STREAMS, self.max_concurrent_streams),
            (SETTING_INITIAL_WINDOW_SIZE, self.initial_window_size),
            (SETTING_MAX_FRAME_SIZE, self.max_frame_size),
            (SETTING_MAX_HEADER_LIST_SIZE, self.max_header_list_size),
        ] {
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(&value.to_be_bytes());
        }
        out
    }
    pub fn decode(payload: &[u8]) -> H2Result<Self> {
        if payload.len() % 6 != 0 { return Err(H2Error::Protocol("bad SETTINGS length".into())); }
        let mut s = Self::default();
        for entry in payload.chunks_exact(6) {
            let id = u16::from_be_bytes([entry[0], entry[1]]);
            let value = u32::from_be_bytes([entry[2], entry[3], entry[4], entry[5]]);
            match id {
                SETTING_HEADER_TABLE_SIZE => s.header_table_size = value,
                SETTING_ENABLE_PUSH => {
                    if value > 1 { return Err(H2Error::Protocol("bad ENABLE_PUSH".into())); }
                    s.enable_push = value == 1;
                }
                SETTING_MAX_CONCURRENT_STREAMS => s.max_concurrent_streams = value,
                SETTING_INITIAL_WINDOW_SIZE => s.initial_window_size = value,
                SETTING_MAX_FRAME_SIZE => s.max_frame_size = value,
                SETTING_MAX_HEADER_LIST_SIZE => s.max_header_list_size = value,
                _ => {} // unknown settings are ignored, as required by RFC 7540
            }
        }
        s.validate()?;
        Ok(s)
    }
    pub fn frame(&self) -> Frame { Frame::new(FRAME_SETTINGS, 0, 0, self.encode()) }
    pub fn ack_frame() -> Frame { Frame::new(FRAME_SETTINGS, FLAG_ACK, 0, Vec::new()) }
}

// ---------------------------------------------------------------------------
// HPACK
// ---------------------------------------------------------------------------

pub type Header = (String, String);

const MAX_INDEX: usize = (1 << 31) - 1;
const MAX_STRING: usize = 1 << 20;
const MAX_HEADERS: usize = 512;
const MAX_HEADER_BYTES: usize = 1 << 20;

/// RFC 7541 Appendix A (1-based indexes).
const STATIC_TABLE: &[(&[u8], &[u8])] = &[
    (b":authority", b""),
    (b":method", b"GET"),
    (b":method", b"POST"),
    (b":path", b"/"),
    (b":path", b"/index.html"),
    (b":scheme", b"http"),
    (b":scheme", b"https"),
    (b":status", b"200"),
    (b":status", b"204"),
    (b":status", b"206"),
    (b":status", b"304"),
    (b":status", b"400"),
    (b":status", b"404"),
    (b":status", b"500"),
    (b"accept-charset", b""),
    (b"accept-encoding", b"gzip, deflate"),
    (b"accept-language", b""),
    (b"accept-ranges", b""),
    (b"accept", b""),
    (b"access-control-allow-origin", b""),
    (b"age", b""),
    (b"allow", b""),
    (b"authorization", b""),
    (b"cache-control", b""),
    (b"content-disposition", b""),
    (b"content-encoding", b""),
    (b"content-language", b""),
    (b"content-length", b""),
    (b"content-location", b""),
    (b"content-range", b""),
    (b"content-type", b""),
    (b"cookie", b""),
    (b"date", b""),
    (b"etag", b""),
    (b"expect", b""),
    (b"expires", b""),
    (b"from", b""),
    (b"host", b""),
    (b"if-match", b""),
    (b"if-modified-since", b""),
    (b"if-none-match", b""),
    (b"if-range", b""),
    (b"if-unmodified-since", b""),
    (b"last-modified", b""),
    (b"link", b""),
    (b"location", b""),
    (b"max-forwards", b""),
    (b"proxy-authenticate", b""),
    (b"proxy-authorization", b""),
    (b"range", b""),
    (b"referer", b""),
    (b"refresh", b""),
    (b"retry-after", b""),
    (b"server", b""),
    (b"set-cookie", b""),
    (b"strict-transport-security", b""),
    (b"transfer-encoding", b""),
    (b"user-agent", b""),
    (b"vary", b""),
    (b"via", b""),
    (b"www-authenticate", b""),
];
pub const HPACK_STATIC_LEN: usize = 61;

// RFC 7541 Appendix B: (code aligned to LSB, code length in bits).
const HUFFMAN_CODE: [u32; 257] = [
    0x1ff8, 0x7fffd8, 0xfffffe2, 0xfffffe3, 0xfffffe4, 0xfffffe5,
    0xfffffe6, 0xfffffe7, 0xfffffe8, 0xffffea, 0x3ffffffc, 0xfffffe9,
    0xfffffea, 0x3ffffffd, 0xfffffeb, 0xfffffec, 0xfffffed, 0xfffffee,
    0xfffffef, 0xffffff0, 0xffffff1, 0xffffff2, 0x3ffffffe, 0xffffff3,
    0xffffff4, 0xffffff5, 0xffffff6, 0xffffff7, 0xffffff8, 0xffffff9,
    0xffffffa, 0xffffffb, 0x14, 0x3f8, 0x3f9, 0xffa,
    0x1ff9, 0x15, 0xf8, 0x7fa, 0x3fa, 0x3fb,
    0xf9, 0x7fb, 0xfa, 0x16, 0x17, 0x18,
    0x0, 0x1, 0x2, 0x19, 0x1a, 0x1b,
    0x1c, 0x1d, 0x1e, 0x1f, 0x5c, 0xfb,
    0x7ffc, 0x20, 0xffb, 0x3fc, 0x1ffa, 0x21,
    0x5d, 0x5e, 0x5f, 0x60, 0x61, 0x62,
    0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x6b, 0x6c, 0x6d, 0x6e,
    0x6f, 0x70, 0x71, 0x72, 0xfc, 0x73,
    0xfd, 0x1ffb, 0x7fff0, 0x1ffc, 0x3ffc, 0x22,
    0x7ffd, 0x3, 0x23, 0x4, 0x24, 0x5,
    0x25, 0x26, 0x27, 0x6, 0x74, 0x75,
    0x28, 0x29, 0x2a, 0x7, 0x2b, 0x76,
    0x2c, 0x8, 0x9, 0x2d, 0x77, 0x78,
    0x79, 0x7a, 0x7b, 0x7ffe, 0x7fc, 0x3ffd,
    0x1ffd, 0xffffffc, 0xfffe6, 0x3fffd2, 0xfffe7, 0xfffe8,
    0x3fffd3, 0x3fffd4, 0x3fffd5, 0x7fffd9, 0x3fffd6, 0x7fffda,
    0x7fffdb, 0x7fffdc, 0x7fffdd, 0x7fffde, 0xffffeb, 0x7fffdf,
    0xffffec, 0xffffed, 0x3fffd7, 0x7fffe0, 0xffffee, 0x7fffe1,
    0x7fffe2, 0x7fffe3, 0x7fffe4, 0x1fffdc, 0x3fffd8, 0x7fffe5,
    0x3fffd9, 0x7fffe6, 0x7fffe7, 0xffffef, 0x3fffda, 0x1fffdd,
    0xfffe9, 0x3fffdb, 0x3fffdc, 0x7fffe8, 0x7fffe9, 0x1fffde,
    0x7fffea, 0x3fffdd, 0x3fffde, 0xfffff0, 0x1fffdf, 0x3fffdf,
    0x7fffeb, 0x7fffec, 0x1fffe0, 0x1fffe1, 0x3fffe0, 0x1fffe2,
    0x7fffed, 0x3fffe1, 0x7fffe2, 0x7fffe3, 0xfffea, 0x3fffe2,
    0x3fffe3, 0x3fffe4, 0x7ffff0, 0x3fffe5, 0x3fffe6, 0x7ffff1,
    0x3ffffe0, 0x3ffffe1, 0xfffeb, 0x7fff1, 0x3fffe7, 0x7ffff2,
    0x3fffe8, 0x1ffffec, 0x3ffffe2, 0x3ffffe3, 0x3ffffe4, 0x7ffffde,
    0x7ffffdf, 0x3ffffe5, 0xfffff1, 0x1ffffed, 0x7fff2, 0x1fffe3,
    0x3ffffe6, 0x7ffffe0, 0x7ffffe1, 0x3ffffe7, 0x7ffffe2, 0xfffff2,
    0x1fffe4, 0x1fffe5, 0x3ffffe8, 0x3ffffe9, 0xffffffd, 0x7ffffe3,
    0x7ffffe4, 0x7ffffe5, 0xfffec, 0xfffff3, 0xfffed, 0x1fffe6,
    0x3fffe9, 0x1fffe7, 0x1fffe8, 0x7ffff3, 0x3fffea, 0x3fffeb,
    0x1ffffee, 0x1ffffef, 0xfffff4, 0xfffff5, 0x3ffffea, 0x7ffff4,
    0x3ffffeb, 0x7ffffe6, 0x3ffffec, 0x3ffffed, 0x7ffffe7, 0x7ffffe8,
    0x7ffffe9, 0x7ffffea, 0x7ffffeb, 0xffffffe, 0x7ffffec, 0x7ffffed,
    0x7ffffee, 0x7ffffef, 0x7fffff0, 0x3ffffee, 0x3fffffff,
];
const HUFFMAN_LEN: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28,
    28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 6, 10, 10, 12,
    13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6,
    5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8,
    15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6,
    15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7,
    6, 6, 6, 5, 6, 7, 6, 5, 5, 6, 7, 7,
    7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20,
    22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23,
    24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23,
    22, 23, 23, 24, 22, 21, 20, 22, 22, 23, 23, 21,
    23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21,
    23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23,
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27,
    27, 26, 24, 25, 19, 21, 26, 27, 27, 26, 27, 24,
    21, 21, 26, 26, 28, 27, 27, 27, 20, 24, 20, 21,
    22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23,
    26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27,
    27, 27, 27, 26, 30,
];

fn huffman_lookup() -> &'static [Vec<(u32, u16)>; 31] {
    static TABLE: OnceLock<[Vec<(u32, u16)>; 31]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: [Vec<(u32, u16)>; 31] = array::from_fn(|_| Vec::new());
        for sym in 0..=256u16 {
            if sym == 256 { continue; } // EOS only appears as padding
            let len = HUFFMAN_LEN[sym as usize] as usize;
            table[len].push((HUFFMAN_CODE[sym as usize], sym));
        }
        for bucket in &mut table { bucket.sort_unstable_by_key(|&(code, _)| code); }
        table
    })
}

pub fn huffman_decode(data: &[u8]) -> H2Result<Vec<u8>> {
    let table = huffman_lookup();
    let mut out = Vec::with_capacity(data.len() * 2);
    let mut code = 0u32;
    let mut len = 0usize;
    for &byte in data {
        for shift in (0..8).rev() {
            code = (code << 1) | u32::from((byte >> shift) & 1);
            len += 1;
            if let Ok(i) = table[len].binary_search_by_key(&code, |&(c, _)| c) {
                let sym = table[len][i].1;
                if sym == 256 { return Err(H2Error::Hpack("EOS in huffman string".into())); }
                out.push(sym as u8);
                code = 0;
                len = 0;
            } else if len == 30 {
                return Err(H2Error::Hpack("invalid huffman code".into()));
            }
        }
    }
    if len > 0 && (len > 7 || code != (1u32 << len) - 1) {
        return Err(H2Error::Hpack("invalid huffman padding".into()));
    }
    Ok(out)
}

pub fn huffman_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u64;
    let mut bits = 0u32;
    for &byte in data {
        let len = HUFFMAN_LEN[byte as usize] as u32;
        acc = (acc << len) | u64::from(HUFFMAN_CODE[byte as usize]);
        bits += len;
        while bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    if bits > 0 {
        let pad = 8 - bits;
        out.push(((acc << pad) | ((1u64 << pad) - 1)) as u8);
    }
    out
}

fn encode_int(out: &mut Vec<u8>, mut value: usize, prefix_bits: u8, pattern: u8) {
    let max = (1usize << prefix_bits) - 1;
    if value < max {
        out.push(pattern | value as u8);
        return;
    }
    out.push(pattern | max as u8);
    value -= max;
    while value >= 128 {
        out.push((value as u8 & 0x7f) | 0x80);
        value /= 128;
    }
    out.push(value as u8);
}

fn decode_int(input: &[u8], pos: &mut usize, prefix_bits: u8, first: u8) -> H2Result<usize> {
    let max = (1usize << prefix_bits) - 1;
    let mut value = (first & max as u8) as usize;
    if value < max { return Ok(value); }
    let mut shift = 0usize;
    loop {
        if *pos >= input.len() { return Err(H2Error::Hpack("truncated integer".into())); }
        let byte = input[*pos];
        *pos += 1;
        if shift > 28 { return Err(H2Error::Hpack("integer too long".into())); }
        value = value
            .checked_add((byte as usize & 0x7f) << shift)
            .ok_or_else(|| H2Error::Hpack("integer overflow".into()))?;
        if value > MAX_INDEX { return Err(H2Error::Hpack("integer too large".into())); }
        if byte & 0x80 == 0 { return Ok(value); }
        shift += 7;
    }
}

fn static_entry(index: usize) -> Option<(&'static [u8], &'static [u8])> {
    if index == 0 || index > HPACK_STATIC_LEN { None } else { Some(STATIC_TABLE[index - 1]) }
}

pub mod hpack {
    use super::*;

    /// HPACK encoder with a FIFO dynamic table and optional Huffman strings.
    #[derive(Debug)]
    pub struct Encoder {
        max_size: usize,
        table: Vec<(Vec<u8>, Vec<u8>)>,
        size: usize,
        use_huffman: bool,
        pending_smallest: Option<usize>,
    }
    impl Default for Encoder {
        fn default() -> Self { Self::new() }
    }
    impl Encoder {
        pub fn new() -> Self { Self::with_max_size(4096) }
        pub fn with_max_size(max_size: usize) -> Self {
            Self { max_size, table: Vec::new(), size: 0, use_huffman: true, pending_smallest: None }
        }
        pub fn set_huffman(&mut self, enabled: bool) { self.use_huffman = enabled; }
        pub fn set_max_size(&mut self, max_size: usize) {
            if max_size != self.max_size {
                if max_size < self.max_size {
                    self.pending_smallest = Some(self.pending_smallest.map_or(max_size, |v| v.min(max_size)));
                }
                self.max_size = max_size;
                self.evict_to(max_size);
            }
        }
        pub fn table_len(&self) -> usize { self.table.len() }
        pub fn table_size(&self) -> usize { self.size }
        fn evict_to(&mut self, budget: usize) {
            while self.size > budget && !self.table.is_empty() {
                let last = self.table.pop().unwrap();
                self.size -= last.0.len() + last.1.len() + 32;
            }
        }
        fn add(&mut self, name: &[u8], value: &[u8]) {
            let cost = name.len() + value.len() + 32;
            if cost > self.max_size {
                self.table.clear();
                self.size = 0;
                return;
            }
            self.evict_to(self.max_size.saturating_sub(cost));
            self.table.insert(0, (name.to_vec(), value.to_vec()));
            self.size += cost;
        }
        fn find(&self, name: &[u8], value: Option<&[u8]>) -> Option<usize> {
            if let Some((n, _)) = static_entry_range(name, value) { return Some(n); }
            for (i, entry) in self.table.iter().enumerate() {
                if entry.0 == name && value.map_or(true, |v| entry.1 == v) {
                    return Some(HPACK_STATIC_LEN + 1 + i);
                }
            }
            None
        }
        fn encode_string(&self, out: &mut Vec<u8>, value: &[u8]) {
            let huff = huffman_encode(value);
            if self.use_huffman && huff.len() < value.len() {
                encode_int(out, huff.len(), 7, 0x80);
                out.extend_from_slice(&huff);
            } else {
                encode_int(out, value.len(), 7, 0);
                out.extend_from_slice(value);
            }
        }
        /// Encode a complete header block, updating the dynamic table.
        pub fn encode(&mut self, headers: &[Header]) -> Vec<u8> {
            let mut out = Vec::new();
            if let Some(smallest) = self.pending_smallest.take() {
                if smallest != self.max_size {
                    encode_int(&mut out, smallest, 5, 0x20);
                }
                encode_int(&mut out, self.max_size, 5, 0x20);
            }
            for (name, value) in headers {
                let n = name.as_bytes();
                let v = value.as_bytes();
                if let Some(index) = self.find(n, Some(v)) {
                    encode_int(&mut out, index, 7, 0x80);
                    continue;
                }
                match self.find(n, None) {
                    Some(index) => {
                        encode_int(&mut out, index, 6, 0x40);
                        self.encode_string(&mut out, v);
                    }
                    None => {
                        encode_int(&mut out, 0, 6, 0x40);
                        self.encode_string(&mut out, n);
                        self.encode_string(&mut out, v);
                    }
                }
                self.add(n, v);
            }
            out
        }
        /// Same as `encode`, but emits never-indexed literals for sensitive
        /// fields such as `cookie` or `authorization`.
        pub fn encode_sensitive(&mut self, headers: &[Header], sensitive: &[&str]) -> Vec<u8> {
            let mut out = Vec::new();
            if let Some(smallest) = self.pending_smallest.take() {
                if smallest != self.max_size { encode_int(&mut out, smallest, 5, 0x20); }
                encode_int(&mut out, self.max_size, 5, 0x20);
            }
            for (name, value) in headers {
                let n = name.as_bytes();
                let v = value.as_bytes();
                if sensitive.iter().any(|s| s.eq_ignore_ascii_case(name)) {
                    encode_int(&mut out, 0, 4, 0x10);
                    self.encode_string(&mut out, n);
                    self.encode_string(&mut out, v);
                } else if let Some(index) = self.find(n, Some(v)) {
                    encode_int(&mut out, index, 7, 0x80);
                } else {
                    match self.find(n, None) {
                        Some(index) => encode_int(&mut out, index, 6, 0x40),
                        None => {
                            encode_int(&mut out, 0, 6, 0x40);
                            self.encode_string(&mut out, n);
                        }
                    }
                    self.encode_string(&mut out, v);
                    self.add(n, v);
                }
            }
            out
        }
    }

    fn static_entry_range(name: &[u8], value: Option<&[u8]>) -> Option<(usize, &'static [u8])> {
        for (i, (n, v)) in STATIC_TABLE.iter().enumerate() {
            if *n == name && value.map_or(true, |want| *v == want) {
                return Some((i + 1, v));
            }
        }
        None
    }

    /// HPACK decoder with independent dynamic table state.
    #[derive(Debug)]
    pub struct Decoder {
        max_allowed: usize,
        max_size: usize,
        table: VecDeque<(Vec<u8>, Vec<u8>)>,
        size: usize,
    }
    impl Default for Decoder {
        fn default() -> Self { Self::new(4096) }
    }
    impl Decoder {
        pub fn new(max_allowed: usize) -> Self {
            Self { max_allowed, max_size: max_allowed, table: VecDeque::new(), size: 0 }
        }
        pub fn set_max_allowed(&mut self, max: usize) -> H2Result<()> {
            self.max_allowed = max;
            self.set_max_size(self.max_size.min(max))
        }
        pub fn set_max_size(&mut self, max: usize) -> H2Result<()> {
            if max > self.max_allowed {
                return Err(H2Error::Hpack("table size exceeds allowed".into()));
            }
            self.max_size = max;
            while self.size > max {
                let old = self.table.pop_back().unwrap();
                self.size -= old.0.len() + old.1.len() + 32;
            }
            Ok(())
        }
        pub fn table_len(&self) -> usize { self.table.len() }
        pub fn table_size(&self) -> usize { self.size }
        fn lookup(&self, index: usize) -> H2Result<(Vec<u8>, Vec<u8>)> {
            if let Some((n, v)) = static_entry(index) {
                return Ok((n.to_vec(), v.to_vec()));
            }
            let dyn_index = index.checked_sub(HPACK_STATIC_LEN + 1)
                .ok_or_else(|| H2Error::Hpack("invalid header index 0".into()))?;
            self.table.get(dyn_index).cloned()
                .ok_or_else(|| H2Error::Hpack("header index out of range".into()))
        }
        fn add(&mut self, name: Vec<u8>, value: Vec<u8>) {
            let cost = name.len() + value.len() + 32;
            if cost > self.max_size {
                self.table.clear();
                self.size = 0;
                return;
            }
            while self.size + cost > self.max_size {
                let old = self.table.pop_back().unwrap();
                self.size -= old.0.len() + old.1.len() + 32;
            }
            self.table.push_front((name, value));
            self.size += cost;
        }
        fn decode_string(input: &[u8], pos: &mut usize) -> H2Result<Vec<u8>> {
            if *pos >= input.len() { return Err(H2Error::Hpack("missing string".into())); }
            let first = input[*pos];
            *pos += 1;
            let len = decode_int(input, pos, 7, first)?;
            if len > MAX_STRING { return Err(H2Error::Hpack("string too long".into())); }
            let end = pos.checked_add(len).ok_or_else(|| H2Error::Hpack("string overflow".into()))?;
            if end > input.len() { return Err(H2Error::Hpack("truncated string".into())); }
            let data = &input[*pos..end];
            *pos = end;
            if first & 0x80 == 0 { Ok(data.to_vec()) } else { huffman_decode(data) }
        }
        pub fn decode(&mut self, input: &[u8]) -> H2Result<Vec<Header>> {
            let mut out: Vec<Header> = Vec::new();
            let mut total = 0usize;
            let mut pos = 0usize;
            while pos < input.len() {
                let first = input[pos];
                pos += 1;
                if first & 0x80 != 0 {
                    let index = decode_int(input, &mut pos, 7, first)?;
                    let (name, value) = self.lookup(index)?;
                    total += name.len() + value.len();
                    out.push((String::from_utf8_lossy(&name).into_owned(), String::from_utf8_lossy(&value).into_owned()));
                } else if first & 0x40 != 0 {
                    let index = decode_int(input, &mut pos, 6, first)?;
                    let name = if index == 0 { Self::decode_string(input, &mut pos)? } else { self.lookup(index)?.0 };
                    let value = Self::decode_string(input, &mut pos)?;
                    total += name.len() + value.len();
                    out.push((String::from_utf8_lossy(&name).into_owned(), String::from_utf8_lossy(&value).into_owned()));
                    self.add(name, value);
                } else if first & 0x20 != 0 {
                    let max = decode_int(input, &mut pos, 5, first)?;
                    self.set_max_size(max)?;
                } else {
                    let index = decode_int(input, &mut pos, 4, first)?;
                    let name = if index == 0 { Self::decode_string(input, &mut pos)? } else { self.lookup(index)?.0 };
                    let value = Self::decode_string(input, &mut pos)?;
                    total += name.len() + value.len();
                    out.push((String::from_utf8_lossy(&name).into_owned(), String::from_utf8_lossy(&value).into_owned()));
                }
                if out.len() > MAX_HEADERS || total > MAX_HEADER_BYTES {
                    return Err(H2Error::Hpack("header list too large".into()));
                }
            }
            Ok(out)
        }
    }
}

// ---------------------------------------------------------------------------
// Streams, priorities, events
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamState {
    Idle,
    Open,
    HalfClosedLocal,
    HalfClosedRemote,
    Closed,
    ReservedRemote,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Priority {
    pub exclusive: bool,
    pub stream_dependency: u32,
    pub weight: u8,
}
impl Default for Priority {
    fn default() -> Self { Self { exclusive: false, stream_dependency: 0, weight: 16 } }
}
impl Priority {
    pub fn encode(&self) -> Vec<u8> {
        let dep = self.stream_dependency | if self.exclusive { 1 << 31 } else { 0 };
        let mut out = dep.to_be_bytes().to_vec();
        out.push(self.weight);
        out
    }
    pub fn decode(payload: &[u8]) -> H2Result<Self> {
        if payload.len() < 5 { return Err(H2Error::Protocol("short PRIORITY".into())); }
        let dep = parse_u32(payload)?;
        Ok(Self {
            exclusive: dep & 0x8000_0000 != 0,
            stream_dependency: dep & 0x7fff_ffff,
            weight: payload[4],
        })
    }
}

#[derive(Clone, Debug)]
pub struct H2Stream {
    pub id: u32,
    pub state: StreamState,
    pub priority: Priority,
    pub request_headers: Vec<Header>,
    pub response_headers: Vec<Header>,
    pub body: Vec<u8>,
    pub send_window: i64,
    pub recv_window: i64,
    pub error: Option<u32>,
    pub promised_by: Option<u32>,
}
impl H2Stream {
    pub fn new(id: u32, send_window: i64, recv_window: i64) -> Self {
        Self {
            id,
            state: StreamState::Idle,
            priority: Priority::default(),
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            body: Vec::new(),
            send_window,
            recv_window,
            error: None,
            promised_by: None,
        }
    }
    pub fn status(&self) -> Option<u16> {
        header_value(&self.response_headers, ":status")?.parse().ok()
    }
    pub fn response(&self) -> H2Response {
        H2Response {
            status: self.status().unwrap_or(0),
            headers: self.response_headers.clone(),
            body: self.body.clone(),
        }
    }
    pub fn is_complete(&self) -> bool { self.state == StreamState::Closed }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct H2Response {
    pub status: u16,
    pub headers: Vec<Header>,
    pub body: Vec<u8>,
}
impl H2Response {
    pub fn text(&self) -> String { String::from_utf8_lossy(&self.body).into_owned() }
    pub fn header(&self, name: &str) -> Option<&str> { header_value(&self.headers, name) }
}

pub fn header_value<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H2Event {
    Settings { settings: Settings },
    SettingsAck,
    Ping { payload: [u8; 8] },
    PingAck,
    GoAway { last_stream_id: u32, error_code: u32, debug_data: Vec<u8> },
    StreamReset { stream_id: u32, error_code: u32 },
    WindowUpdate { stream_id: u32, increment: u32 },
    Priority { stream_id: u32, priority: Priority },
    ResponseHeaders { stream_id: u32, status: u16, headers: Vec<Header> },
    Data { stream_id: u32, bytes: Vec<u8>, end_stream: bool },
    HeaderFragment { stream_id: u32 },
    StreamComplete { stream_id: u32, response: H2Response },
    PushPromise { stream_id: u32, promised_stream_id: u32, headers: Vec<Header> },
    UnknownFrame { ty: u8, stream_id: u32 },
}

struct PendingHeaders {
    stream_id: u32,
    promised_id: Option<u32>,
    block: Vec<u8>,
    end_stream: bool,
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

pub struct H2Connection<T> {
    transport: T,
    encoder: hpack::Encoder,
    decoder: hpack::Decoder,
    local_settings: Settings,
    peer_settings: Settings,
    streams: BTreeMap<u32, H2Stream>,
    next_stream_id: u32,
    highest_peer_stream_id: u32,
    connection_send_window: i64,
    connection_recv_window: i64,
    preface_sent: bool,
    settings_sent: bool,
    local_settings_acked: bool,
    goaway: Option<(u32, u32)>,
    events: VecDeque<H2Event>,
    pending: Option<PendingHeaders>,
}
impl<T: Read + Write> H2Connection<T> {
    pub fn new(transport: T) -> Self { Self::with_settings(transport, Settings::default()) }
    pub fn with_settings(transport: T, local: Settings) -> Self {
        let mut s = Self {
            transport,
            encoder: hpack::Encoder::new(),
            decoder: hpack::Decoder::new(local.header_table_size as usize),
            local_settings: local,
            peer_settings: Settings::default(),
            streams: BTreeMap::new(),
            next_stream_id: 1,
            highest_peer_stream_id: 0,
            connection_send_window: Settings::default().initial_window_size as i64,
            connection_recv_window: local.initial_window_size as i64,
            preface_sent: false,
            settings_sent: false,
            local_settings_acked: false,
            goaway: None,
            events: VecDeque::new(),
            pending: None,
        };
        s.encoder.set_max_size(s.peer_settings.header_table_size as usize);
        s
    }

    pub fn transport(&self) -> &T { &self.transport }
    pub fn transport_mut(&mut self) -> &mut T { &mut self.transport }
    pub fn local_settings(&self) -> Settings { self.local_settings }
    pub fn peer_settings(&self) -> Settings { self.peer_settings }
    pub fn stream(&self, id: u32) -> Option<&H2Stream> { self.streams.get(&id) }
    pub fn streams(&self) -> impl Iterator<Item = &H2Stream> { self.streams.values() }
    pub fn next_stream_id(&self) -> u32 { self.next_stream_id }
    pub fn connection_send_window(&self) -> i64 { self.connection_send_window }
    pub fn send_window(&self, id: u32) -> Option<i64> {
        if id == 0 { Some(self.connection_send_window) } else { self.streams.get(&id).map(|s| s.send_window) }
    }
    pub fn is_goaway(&self) -> bool { self.goaway.is_some() }
    pub fn is_handshake_done(&self) -> bool { self.preface_sent && self.settings_sent && self.local_settings_acked }
    pub fn drain_events(&mut self) -> Vec<H2Event> { self.events.drain(..).collect() }

    fn write_frame(&mut self, frame: Frame) -> H2Result<()> {
        let bytes = frame.encode_checked()?;
        self.transport.write_all(&bytes)?;
        self.transport.flush()?;
        Ok(())
    }

    /// Send the client connection preface and initial SETTINGS.
    pub fn connect(&mut self) -> H2Result<()> {
        self.local_settings.validate()?;
        self.transport.write_all(CLIENT_PREFACE)?;
        self.write_frame(self.local_settings.frame())?;
        self.preface_sent = true;
        self.settings_sent = true;
        self.decoder.set_max_allowed(self.local_settings.header_table_size as usize)?;
        Ok(())
    }

    /// Send updated local SETTINGS (no ACK).
    pub fn send_settings(&mut self, settings: Settings) -> H2Result<()> {
        settings.validate()?;
        self.local_settings = settings;
        self.decoder.set_max_allowed(settings.header_table_size as usize)?;
        self.write_frame(settings.frame())
    }

    pub fn send_ping(&mut self, payload: [u8; 8]) -> H2Result<()> {
        self.write_frame(Frame::new(FRAME_PING, 0, 0, payload.to_vec()))
    }
    fn send_ping_ack(&mut self, payload: [u8; 8]) -> H2Result<()> {
        self.write_frame(Frame::new(FRAME_PING, FLAG_ACK, 0, payload.to_vec()))
    }
    pub fn send_goaway(&mut self, last_stream_id: u32, error_code: u32, debug_data: &[u8]) -> H2Result<()> {
        let mut payload = Vec::with_capacity(8 + debug_data.len());
        payload.extend_from_slice(&last_stream_id.to_be_bytes());
        payload.extend_from_slice(&error_code.to_be_bytes());
        payload.extend_from_slice(debug_data);
        self.write_frame(Frame::new(FRAME_GOAWAY, 0, 0, payload))?;
        self.goaway = Some((last_stream_id, error_code));
        Ok(())
    }
    pub fn send_rst_stream(&mut self, id: u32, error_code: u32) -> H2Result<()> {
        if id == 0 { return Err(H2Error::Protocol("RST_STREAM on stream 0".into())); }
        let frame = Frame::new(FRAME_RST_STREAM, 0, id, error_code.to_be_bytes().to_vec());
        self.write_frame(frame)?;
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.state = StreamState::Closed;
            stream.error = Some(error_code);
        }
        Ok(())
    }
    pub fn send_priority(&mut self, id: u32, priority: Priority) -> H2Result<()> {
        if id == 0 { return Err(H2Error::Protocol("PRIORITY on stream 0".into())); }
        if priority.stream_dependency == id {
            return Err(H2Error::Protocol("stream cannot depend on itself".into()));
        }
        self.write_frame(Frame::new(FRAME_PRIORITY, 0, id, priority.encode()))?;
        self.streams.entry(id).or_insert_with(|| {
            H2Stream::new(id, self.peer_settings.initial_window_size as i64, self.local_settings.initial_window_size as i64)
        }).priority = priority;
        Ok(())
    }
    /// Announce additional receive credit to the peer.
    pub fn send_window_update(&mut self, stream_id: u32, increment: u32) -> H2Result<()> {
        if increment == 0 || increment > MAX_WINDOW as u32 {
            return Err(H2Error::FlowControl("invalid window increment".into()));
        }
        let current = if stream_id == 0 {
            self.connection_recv_window
        } else {
            self.streams.get(&stream_id).ok_or(H2Error::Closed(stream_id))?.recv_window
        };
        if current + increment as i64 > MAX_WINDOW {
            return Err(H2Error::FlowControl("window overflow".into()));
        }
        let mut payload = vec![0u8; 4];
        payload.extend_from_slice(&increment.to_be_bytes());
        self.write_frame(Frame::new(FRAME_WINDOW_UPDATE, 0, stream_id, payload))?;
        if stream_id == 0 {
            self.connection_recv_window += increment as i64;
        } else if let Some(stream) = self.streams.get_mut(&stream_id) {
            stream.recv_window += increment as i64;
        }
        Ok(())
    }

    /// Open a new client stream and send its request headers (and body).
    pub fn submit_request(
        &mut self,
        method: &str,
        scheme: &str,
        authority: &str,
        path: &str,
        headers: &[Header],
        body: &[u8],
        priority: Option<Priority>,
    ) -> H2Result<u32> {
        if self.goaway.is_some() { return Err(H2Error::GoAway { last_stream_id: 0, error_code: 0 }); }
        if self.peer_settings.max_concurrent_streams != 0 {
            let active = self.streams.values()
                .filter(|s| matches!(s.state, StreamState::Open | StreamState::HalfClosedLocal | StreamState::HalfClosedRemote))
                .count() as u32;
            if active >= self.peer_settings.max_concurrent_streams {
                return Err(H2Error::Protocol("max concurrent streams exceeded".into()));
            }
        }
        let id = self.next_stream_id;
        self.next_stream_id = self.next_stream_id.checked_add(2)
            .ok_or_else(|| H2Error::Protocol("stream id exhausted".into()))?;
        let send_window = self.peer_settings.initial_window_size as i64;
        let recv_window = self.local_settings.initial_window_size as i64;
        let mut stream = H2Stream::new(id, send_window, recv_window);
        stream.state = StreamState::Open;
        if let Some(p) = priority { stream.priority = p; }
        self.streams.insert(id, stream);

        let mut list: Vec<Header> = Vec::with_capacity(4 + headers.len());
        list.push((":method".into(), method.to_string()));
        list.push((":scheme".into(), scheme.to_string()));
        list.push((":authority".into(), authority.to_string()));
        list.push((":path".into(), path.to_string()));
        list.extend_from_slice(headers);
        let block = self.encoder.encode(&list);
        self.write_headers_block(id, &block, priority, body.is_empty())?;
        if body.is_empty() {
            if let Some(s) = self.streams.get_mut(&id) { s.state = StreamState::HalfClosedLocal; }
        } else {
            self.send_data(id, body, true)?;
        }
        Ok(id)
    }

    /// Emit a HEADERS block, splitting it into CONTINUATION frames when the
    /// block does not fit into the peer's advertised maximum frame size.
    fn write_headers_block(
        &mut self,
        id: u32,
        block: &[u8],
        priority: Option<Priority>,
        end_stream: bool,
    ) -> H2Result<()> {
        let limit = self.peer_settings.max_frame_size as usize;
        let mut first = Vec::new();
        if let Some(p) = priority { first.extend_from_slice(&p.encode()); }
        let room = limit.saturating_sub(first.len()).max(1);
        let mut parts: Vec<&[u8]> = block.chunks(room).collect();
        if parts.is_empty() { parts.push(&[]); }
        let mut flags = 0;
        if priority.is_some() { flags |= FLAG_PRIORITY; }
        if end_stream { flags |= FLAG_END_STREAM; }
        if parts.len() == 1 { flags |= FLAG_END_HEADERS; }
        first.extend_from_slice(parts[0]);
        self.write_frame(Frame::new(FRAME_HEADERS, flags, id, first))?;
        for (i, part) in parts.iter().enumerate().skip(1) {
            let flags = if i + 1 == parts.len() { FLAG_END_HEADERS } else { 0 };
            self.write_frame(Frame::new(FRAME_CONTINUATION, flags, id, part.to_vec()))?;
        }
        Ok(())
    }

    fn send_data_inner(&mut self, id: u32, data: &[u8], end_stream: bool) -> H2Result<()> {
        let available = self.connection_send_window.min(
            self.streams.get(&id).ok_or(H2Error::Closed(id))?.send_window,
        );
        if data.len() as i64 > available {
            return Err(H2Error::FlowControl("insufficient flow-control window".into()));
        }
        let limit = self.peer_settings.max_frame_size as usize;
        let mut offset = 0usize;
        while offset < data.len() {
            let end = (offset + limit).min(data.len());
            let last = end == data.len();
            let flags = if last && end_stream { FLAG_END_STREAM } else { 0 };
            self.write_frame(Frame::new(FRAME_DATA, flags, id, data[offset..end].to_vec()))?;
            offset = end;
        }
        self.connection_send_window -= data.len() as i64;
        if let Some(stream) = self.streams.get_mut(&id) {
            stream.send_window -= data.len() as i64;
            if end_stream {
                stream.state = match stream.state {
                    StreamState::Open => StreamState::HalfClosedLocal,
                    StreamState::HalfClosedRemote => StreamState::Closed,
                    other => other,
                };
            }
        }
        Ok(())
    }
    pub fn send_data(&mut self, id: u32, data: &[u8], end_stream: bool) -> H2Result<()> {
        self.send_data_inner(id, data, end_stream)
    }

    /// Read and process one frame, returning the resulting application event.
    pub fn recv_frame(&mut self) -> H2Result<H2Event> {
        let frame = Frame::read(&mut self.transport)?;
        self.handle_frame(frame)
    }

    /// Process an already-decoded frame (used by recorded-frame tests).
    pub fn handle_frame(&mut self, frame: Frame) -> H2Result<H2Event> {
        if frame.payload.len() > self.peer_settings.max_frame_size as usize
            && frame.ty != FRAME_SETTINGS
            && frame.ty != FRAME_HEADERS
            && frame.ty != FRAME_CONTINUATION
        {
            return Err(H2Error::Protocol("frame exceeds peer max frame size".into()));
        }
        match frame.ty {
            FRAME_DATA => self.handle_data(&frame),
            FRAME_HEADERS => self.handle_headers(frame),
            FRAME_PRIORITY => self.handle_priority(&frame),
            FRAME_RST_STREAM => self.handle_rst_stream(&frame),
            FRAME_SETTINGS => self.handle_settings(&frame),
            FRAME_PUSH_PROMISE => self.handle_push_promise(frame),
            FRAME_PING => self.handle_ping(&frame),
            FRAME_GOAWAY => self.handle_goaway(&frame),
            FRAME_WINDOW_UPDATE => self.handle_window_update(&frame),
            FRAME_CONTINUATION => self.handle_continuation(&frame),
            _ => Ok(H2Event::UnknownFrame { ty: frame.ty, stream_id: frame.stream_id }),
        }
    }

    fn handle_data(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.stream_id == 0 { return Err(H2Error::Protocol("DATA on stream 0".into())); }
        let mut payload = frame.payload.as_slice();
        if frame.flags & FLAG_PADDED != 0 {
            if payload.is_empty() { return Err(H2Error::Protocol("missing pad length".into())); }
            let pad = payload[0] as usize;
            payload = &payload[1..];
            if pad > payload.len() { return Err(H2Error::Protocol("bad padding".into())); }
            payload = &payload[..payload.len() - pad];
        }
        let end = frame.flags & FLAG_END_STREAM != 0;
        let len = payload.len();
        let mut complete = false;
        {
            let stream = self.streams.get_mut(&frame.stream_id).ok_or(H2Error::Closed(frame.stream_id))?;
            if stream.state == StreamState::Closed { return Err(H2Error::Closed(frame.stream_id)); }
            stream.body.extend_from_slice(payload);
            if stream.recv_window < len as i64 {
                return Err(H2Error::FlowControl("data exceeds receive window".into()));
            }
            stream.recv_window -= len as i64;
            if end {
                stream.state = StreamState::Closed;
                complete = true;
            }
        }
        if self.connection_recv_window < len as i64 {
            return Err(H2Error::FlowControl("data exceeds connection receive window".into()));
        }
        self.connection_recv_window -= len as i64;
        let mut updates = Vec::new();
        let threshold = (self.local_settings.initial_window_size / 2).max(1) as i64;
        if self.connection_recv_window <= threshold {
            let want = self.local_settings.initial_window_size as i64 - self.connection_recv_window;
            let inc = want.min(MAX_WINDOW - self.connection_recv_window);
            if inc > 0 { self.connection_recv_window += inc; updates.push((0, inc as u32)); }
        }
        if let Some(stream) = self.streams.get(&frame.stream_id) {
            if !complete && stream.recv_window <= threshold {
                let want = self.local_settings.initial_window_size as i64 - stream.recv_window;
                let inc = want.min(MAX_WINDOW - stream.recv_window);
                if inc > 0 { updates.push((frame.stream_id, inc as u32)); }
            }
        }
        for (id, inc) in updates { self.send_window_update(id, inc)?; }
        if complete {
            let response = self.streams[&frame.stream_id].response();
            self.events.push_back(H2Event::StreamComplete { stream_id: frame.stream_id, response });
        }
        Ok(H2Event::Data { stream_id: frame.stream_id, bytes: payload.to_vec(), end_stream: end })
    }

    fn extract_block<'a>(&self, payload: &'a [u8], flags: u8) -> H2Result<(Vec<u8>, Option<Priority>)> {
        let mut off = 0usize;
        let pad = if flags & FLAG_PADDED != 0 {
            let p = *payload.first().ok_or_else(|| H2Error::Protocol("missing pad length".into()))? as usize;
            off += 1;
            p
        } else { 0 };
        let priority = if flags & FLAG_PRIORITY != 0 {
            let p = Priority::decode(&payload.get(off..).ok_or_else(|| H2Error::Protocol("short PRIORITY".into()))?)?;
            off += 5;
            Some(p)
        } else { None };
        let end = payload.len().checked_sub(pad).ok_or_else(|| H2Error::Protocol("bad padding".into()))?;
        if end < off { return Err(H2Error::Protocol("bad padding".into())); }
        Ok((payload[off..end].to_vec(), priority))
    }

    fn handle_headers(&mut self, frame: Frame) -> H2Result<H2Event> {
        let (block, priority) = self.extract_block(&frame.payload, frame.flags)?;
        if frame.flags & FLAG_END_HEADERS == 0 {
            self.pending = Some(PendingHeaders {
                stream_id: frame.stream_id,
                promised_id: None,
                block,
                end_stream: frame.flags & FLAG_END_STREAM != 0,
            });
            return Ok(H2Event::HeaderFragment { stream_id: frame.stream_id });
        }
        self.apply_headers(frame.stream_id, None, &block, frame.flags & FLAG_END_STREAM != 0, priority)
    }

    fn handle_push_promise(&mut self, frame: Frame) -> H2Result<H2Event> {
        if !self.peer_settings.enable_push {
            return Err(H2Error::Protocol("server push disabled".into()));
        }
        let (mut block, _priority) = self.extract_block(&frame.payload, frame.flags)?;
        if block.len() < 4 { return Err(H2Error::Protocol("short PUSH_PROMISE".into())); }
        let promised = u32::from_be_bytes([block[0] & 0x7f, block[1], block[2], block[3]]);
        if promised == 0 || promised % 2 != 0 {
            return Err(H2Error::Protocol("invalid promised stream id".into()));
        }
        block.drain(..4);
        if frame.flags & FLAG_END_HEADERS == 0 {
            self.pending = Some(PendingHeaders {
                stream_id: frame.stream_id,
                promised_id: Some(promised),
                block,
                end_stream: false,
            });
            return Ok(H2Event::HeaderFragment { stream_id: frame.stream_id });
        }
        self.apply_headers(frame.stream_id, Some(promised), &block, false, None)
    }

    fn handle_continuation(&mut self, frame: &Frame) -> H2Result<H2Event> {
        let pending = self.pending.take().ok_or_else(|| H2Error::Protocol("unexpected CONTINUATION".into()))?;
        if pending.stream_id != frame.stream_id {
            return Err(H2Error::Protocol("CONTINUATION stream mismatch".into()));
        }
        let mut block = pending.block;
        block.extend_from_slice(&frame.payload);
        if frame.flags & FLAG_END_HEADERS == 0 {
            self.pending = Some(PendingHeaders {
                stream_id: pending.stream_id,
                promised_id: pending.promised_id,
                block,
                end_stream: pending.end_stream,
            });
            return Ok(H2Event::HeaderFragment { stream_id: frame.stream_id });
        }
        self.apply_headers(frame.stream_id, pending.promised_id, &block, pending.end_stream, None)
    }

    fn apply_headers(
        &mut self,
        stream_id: u32,
        promised_id: Option<u32>,
        block: &[u8],
        end_stream: bool,
        priority: Option<Priority>,
    ) -> H2Result<H2Event> {
        let headers = self.decoder.decode(block)?;
        if stream_id > self.highest_peer_stream_id {
            self.highest_peer_stream_id = stream_id;
        }
        if let Some(promised) = promised_id {
            if promised > self.highest_peer_stream_id { self.highest_peer_stream_id = promised; }
            let mut stream = H2Stream::new(promised, self.peer_settings.initial_window_size as i64, self.local_settings.initial_window_size as i64);
            stream.state = StreamState::ReservedRemote;
            stream.request_headers = headers.clone();
            stream.promised_by = Some(stream_id);
            self.streams.insert(promised, stream);
            return Ok(H2Event::PushPromise { stream_id, promised_stream_id: promised, headers });
        }

        let mut complete = false;
        {
            let stream = self.streams.entry(stream_id).or_insert_with(|| {
                H2Stream::new(stream_id, self.peer_settings.initial_window_size as i64, self.local_settings.initial_window_size as i64)
            });
            if stream.state == StreamState::Closed { return Err(H2Error::Closed(stream_id)); }
            if stream_id % 2 == 0 { stream.state = StreamState::ReservedRemote; }
            stream.response_headers = headers.clone();
            if let Some(p) = priority { stream.priority = p; }
            if end_stream {
                stream.state = StreamState::Closed;
                complete = true;
            } else if stream.state == StreamState::Idle || stream.state == StreamState::ReservedRemote {
                stream.state = StreamState::Open;
            }
        }
        let status = header_value(&headers, ":status").and_then(|s| s.parse().ok()).unwrap_or(0);
        if complete {
            let response = self.streams[&stream_id].response();
            self.events.push_back(H2Event::StreamComplete { stream_id, response });
        }
        Ok(H2Event::ResponseHeaders { stream_id, status, headers })
    }

    fn handle_priority(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.stream_id == 0 { return Err(H2Error::Protocol("PRIORITY on stream 0".into())); }
        let priority = Priority::decode(&frame.payload)?;
        if priority.stream_dependency == frame.stream_id {
            return Err(H2Error::Protocol("stream cannot depend on itself".into()));
        }
        self.streams.entry(frame.stream_id).or_insert_with(|| {
            H2Stream::new(frame.stream_id, self.peer_settings.initial_window_size as i64, self.local_settings.initial_window_size as i64)
        }).priority = priority;
        Ok(H2Event::Priority { stream_id: frame.stream_id, priority })
    }

    fn handle_rst_stream(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.stream_id == 0 { return Err(H2Error::Protocol("RST_STREAM on stream 0".into())); }
        let code = parse_u32(&frame.payload)?;
        if let Some(stream) = self.streams.get_mut(&frame.stream_id) {
            stream.state = StreamState::Closed;
            stream.error = Some(code);
        }
        Ok(H2Event::StreamReset { stream_id: frame.stream_id, error_code: code })
    }

    fn handle_settings(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.stream_id != 0 { return Err(H2Error::Protocol("SETTINGS on non-zero stream".into())); }
        if frame.flags & FLAG_ACK != 0 {
            if !frame.payload.is_empty() { return Err(H2Error::Protocol("SETTINGS ACK with payload".into())); }
            self.local_settings_acked = true;
            return Ok(H2Event::SettingsAck);
        }
        let settings = Settings::decode(&frame.payload)?;
        let delta = settings.initial_window_size as i64 - self.peer_settings.initial_window_size as i64;
        self.connection_send_window += delta;
        if self.connection_send_window < 0 || self.connection_send_window > MAX_WINDOW {
            return Err(H2Error::FlowControl("connection window overflow".into()));
        }
        for stream in self.streams.values_mut() {
            stream.send_window += delta;
            if stream.send_window < 0 || stream.send_window > MAX_WINDOW {
                return Err(H2Error::FlowControl("stream window overflow".into()));
            }
        }
        self.peer_settings = settings;
        self.encoder.set_max_size(settings.header_table_size as usize);
        self.write_frame(Settings::ack_frame())?;
        Ok(H2Event::Settings { settings })
    }

    fn handle_ping(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.stream_id != 0 { return Err(H2Error::Protocol("PING on non-zero stream".into())); }
        if frame.payload.len() != 8 { return Err(H2Error::Protocol("bad PING length".into())); }
        let mut payload = [0u8; 8];
        payload.copy_from_slice(&frame.payload);
        if frame.flags & FLAG_ACK == 0 { self.send_ping_ack(payload)?; Ok(H2Event::Ping { payload }) }
        else { Ok(H2Event::PingAck) }
    }

    fn handle_goaway(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.stream_id != 0 { return Err(H2Error::Protocol("GOAWAY on non-zero stream".into())); }
        if frame.payload.len() < 8 { return Err(H2Error::Protocol("short GOAWAY".into())); }
        let last = parse_u32(&frame.payload)?;
        let error_code = parse_u32(&frame.payload[4..])?;
        let debug_data = frame.payload[8..].to_vec();
        for (&id, stream) in self.streams.iter_mut() {
            if id > last && !stream.is_complete() {
                stream.state = StreamState::Closed;
                stream.error = Some(error_code);
            }
        }
        self.goaway = Some((last, error_code));
        Ok(H2Event::GoAway { last_stream_id: last, error_code, debug_data })
    }

    fn handle_window_update(&mut self, frame: &Frame) -> H2Result<H2Event> {
        if frame.payload.len() != 8 { return Err(H2Error::Protocol("bad WINDOW_UPDATE length".into())); }
        let increment = parse_u32(&frame.payload[4..])?;
        if increment == 0 || increment > MAX_WINDOW as u32 {
            return Err(H2Error::Protocol("invalid window increment".into()));
        }
        if frame.stream_id == 0 {
            self.connection_send_window += increment as i64;
            if self.connection_send_window > MAX_WINDOW {
                return Err(H2Error::FlowControl("connection window overflow".into()));
            }
        } else {
            let stream = self.streams.get_mut(&frame.stream_id).ok_or(H2Error::Closed(frame.stream_id))?;
            stream.send_window += increment as i64;
            if stream.send_window > MAX_WINDOW {
                return Err(H2Error::FlowControl("stream window overflow".into()));
            }
        }
        Ok(H2Event::WindowUpdate { stream_id: frame.stream_id, increment })
    }

    /// Consume frames until the selected stream completes (bounded by
    /// `max_frames` to avoid a blocking loop on a silent peer).
    pub fn recv_response(&mut self, stream_id: u32, max_frames: usize) -> H2Result<H2Response> {
        if let Some(stream) = self.streams.get(&stream_id) {
            if stream.is_complete() { return Ok(stream.response()); }
        }
        for _ in 0..max_frames {
            let event = self.recv_frame()?;
            if self.streams.get(&stream_id).is_some_and(|s| s.is_complete()) {
                return Ok(self.streams[&stream_id].response());
            }
            match event {
                H2Event::StreamComplete { stream_id: id, response } if id == stream_id => return Ok(response),
                H2Event::StreamReset { stream_id: id, error_code } if id == stream_id => {
                    return Err(H2Error::Protocol(format!("stream {id} reset: {error_code}")));
                }
                H2Event::GoAway { last_stream_id, error_code, .. } if stream_id > last_stream_id => {
                    return Err(H2Error::GoAway { last_stream_id, error_code });
                }
                _ => {}
            }
        }
        Err(H2Error::Protocol("too many frames without response".into()))
    }
}

