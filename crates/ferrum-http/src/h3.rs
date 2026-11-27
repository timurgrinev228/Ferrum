//! QUIC transport + HTTP/3, self-contained on top of the Ferrum crypto primitives.
//!
//! The TLS 1.3 handshake itself belongs to `ferrum-tls` (agent I). This module
//! consumes the exported QUIC traffic secrets through [`QuicSecrets`] and
//! drives the wire format: long/short headers, packet-number protection,
//! stream frames, flow control, loss recovery, congestion control, QPACK and
//! HTTP/3 frames.
#![allow(unexpected_cfgs)]

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub const QUIC_VERSION_1: u32 = 0x0000_0001;
pub const MAX_UDP_PAYLOAD: usize = 1452;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H3Error {
    Io(String),
    Parse(String),
    Crypto(String),
    FlowControl(String),
    NoKeys(EncryptionLevel),
    NoPeer,
    TlsNotReady,
}

impl std::fmt::Display for H3Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "h3 error: {self:?}")
    }
}
impl std::error::Error for H3Error {}
impl From<io::Error> for H3Error {
    fn from(e: io::Error) -> Self { H3Error::Io(e.to_string()) }
}

// ---------------------------------------------------------------------------
// QUIC varints
// ---------------------------------------------------------------------------

/// Encode a QUIC varint (prefix bits select a 1/2/4/8 byte representation).
pub fn encode_varint(v: u64) -> Vec<u8> {
    if v < 0x40 { vec![v as u8] }
    else if v < 0x4000 {
        let n = 0x4000 | v;
        vec![(n >> 8) as u8, n as u8]
    } else if v < 0x4000_0000 {
        let n = 0x8000_0000 | v;
        vec![(n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, n as u8]
    } else {
        let n = 0xc000_0000_0000_0000 | v;
        vec![(n >> 56) as u8, (n >> 48) as u8, (n >> 40) as u8, (n >> 32) as u8,
             (n >> 24) as u8, (n >> 16) as u8, (n >> 8) as u8, n as u8]
    }
}

/// Decode one QUIC varint; returns `(value, bytes_consumed)`.
pub fn decode_varint(buf: &[u8]) -> Result<(u64, usize), H3Error> {
    let first = *buf.first().ok_or_else(|| H3Error::Parse("empty varint".into()))?;
    match first >> 6 {
        0 => Ok((first as u64 & 0x3f, 1)),
        1 => {
            if buf.len() < 2 { return Err(H3Error::Parse("truncated 2-byte varint".into())); }
            Ok((((first as u64 & 0x3f) << 8) | buf[1] as u64, 2))
        }
        2 => {
            if buf.len() < 4 { return Err(H3Error::Parse("truncated 4-byte varint".into())); }
            Ok((((first as u64 & 0x3f) << 24) | (buf[1] as u64) << 16 |
                 (buf[2] as u64) << 8 | buf[3] as u64, 4))
        }
        _ => {
            if buf.len() < 8 { return Err(H3Error::Parse("truncated 8-byte varint".into())); }
            let mut v = (first as u64 & 0x3f) << 56;
            for i in 1..8 { v |= (buf[i] as u64) << (8 * (7 - i)); }
            Ok((v, 8))
        }
    }
}

// ---------------------------------------------------------------------------
// SHA-256 / HMAC / HKDF (small local copy, no external crate)
// ---------------------------------------------------------------------------

const SHA_K: [u32; 64] = [
    0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
    0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
    0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
    0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
    0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
    0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
    0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
    0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,
                            0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 { w[i] = u32::from_be_bytes(chunk[i*4..i*4+4].try_into().unwrap()); }
        for i in 16..64 {
            let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
            let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
            w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
        }
        let (mut a,mut b,mut c,mut d,mut e,mut f,mut g,mut hh) = (h[0],h[1],h[2],h[3],h[4],h[5],h[6],h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() { out[i*4..i*4+4].copy_from_slice(&v.to_be_bytes()); }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 { k[..32].copy_from_slice(&sha256(key)); }
    else { k[..key.len()].copy_from_slice(key); }
    let mut inner = [0u8; 64 + 64];
    let mut outer = [0u8; 64 + 64];
    for i in 0..64 { inner[i] = k[i] ^ 0x36; outer[i] = k[i] ^ 0x5c; }
    inner[64..64 + data.len()].copy_from_slice(data);
    let ih = sha256(&inner[..64 + data.len()]);
    outer[64..96].copy_from_slice(&ih);
    sha256(&outer[..96])
}

fn hkdf_expand(prk: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut t: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < len {
        let mut input = Vec::with_capacity(t.len() + info.len() + 1);
        input.extend_from_slice(&t);
        input.extend_from_slice(info);
        input.push(counter);
        t = hmac_sha256(prk, &input).to_vec();
        out.extend_from_slice(&t);
        counter = counter.wrapping_add(1);
    }
    out.truncate(len);
    out
}

/// HKDF-Expand-Label with the `quic ` prefix (labels `key`, `iv`, `hp`).
/// Agent I's `ferrum_tls::export_quic_secrets` must use the same construction
/// with the `quic ` prefix as paneer specified.
pub fn hkdf_expand_label_quic(secret: &[u8], label: &str, context: &[u8], len: usize) -> Vec<u8> {
    let full = format!("quic {label}");
    let mut info = Vec::with_capacity(3 + full.len() + 1 + context.len());
    info.extend_from_slice(&(len as u16).to_be_bytes());
    info.push(full.len() as u8);
    info.extend_from_slice(full.as_bytes());
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    hkdf_expand(secret, &info, len)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() { return false; }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b.iter()) { d |= x ^ y; }
    d == 0
}

// ---------------------------------------------------------------------------
// AES + AES-GCM
// ---------------------------------------------------------------------------

// AES-128/192/256, T-table implementation (same math as ferrum-crypto, kept
// local because ferrum-http does not depend on ferrum-crypto directly).
const SBOX: [u8; 256] = [
0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16];

const INV: [u8; 256] = {
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 { inv[SBOX[i] as usize] = i as u8; i += 1; }
    inv
};

const RCON: [u8; 11] = [0, 1, 2, 4, 8, 16, 32, 64, 128, 27, 54];

const fn aes_xtime(x: u8) -> u8 { (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 } }

const fn word(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    b0 as u32 | (b1 as u32) << 8 | (b2 as u32) << 16 | (b3 as u32) << 24
}

const fn build_te(i: usize) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut x = 0usize;
    while x < 256 {
        let s = SBOX[x];
        let s2 = aes_xtime(s);
        let s3 = s2 ^ s;
        t[x] = match i {
            0 => word(s2, s,  s,  s3),
            1 => word(s3, s2, s,  s),
            2 => word(s,  s3, s2, s),
            _ => word(s,  s,  s3, s2),
        };
        x += 1;
    }
    t
}

const fn build_td(i: usize) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut x = 0usize;
    while x < 256 {
        let s = INV[x];
        let s2 = aes_xtime(s);
        let s4 = aes_xtime(s2);
        let s8 = aes_xtime(s4);
        let s9 = s8 ^ s;
        let s11 = s8 ^ s2 ^ s;
        let s13 = s8 ^ s4 ^ s;
        let s14 = s8 ^ s4 ^ s2;
        t[x] = match i {
            0 => word(s14, s9,  s13, s11),
            1 => word(s11, s14, s9,  s13),
            2 => word(s13, s11, s14, s9),
            _ => word(s9,  s13, s11, s14),
        };
        x += 1;
    }
    t
}

const TE0: [u32; 256] = build_te(0);
const TE1: [u32; 256] = build_te(1);
const TE2: [u32; 256] = build_te(2);
const TE3: [u32; 256] = build_te(3);
const TD0: [u32; 256] = build_td(0);
const TD1: [u32; 256] = build_td(1);
const TD2: [u32; 256] = build_td(2);
const TD3: [u32; 256] = build_td(3);

#[inline(always)] fn b0(w: u32) -> usize { (w & 0xff) as usize }
#[inline(always)] fn b1(w: u32) -> usize { ((w >> 8) & 0xff) as usize }
#[inline(always)] fn b2(w: u32) -> usize { ((w >> 16) & 0xff) as usize }
#[inline(always)] fn b3(w: u32) -> usize { (w >> 24) as usize }

fn aes_sub_word(w: u32) -> u32 {
    word(SBOX[b0(w)], SBOX[b1(w)], SBOX[b2(w)], SBOX[b3(w)])
}

fn inv_mix_word(w: u32) -> u32 {
    TD0[SBOX[b0(w)] as usize] ^ TD1[SBOX[b1(w)] as usize]
        ^ TD2[SBOX[b2(w)] as usize] ^ TD3[SBOX[b3(w)] as usize]
}

#[inline(always)]
fn enc_round(s: &mut [u32; 4], rk: &[u32; 4]) {
    let (a, b, c, d) = (s[0], s[1], s[2], s[3]);
    s[0] = TE0[b0(a)] ^ TE1[b1(b)] ^ TE2[b2(c)] ^ TE3[b3(d)] ^ rk[0];
    s[1] = TE0[b0(b)] ^ TE1[b1(c)] ^ TE2[b2(d)] ^ TE3[b3(a)] ^ rk[1];
    s[2] = TE0[b0(c)] ^ TE1[b1(d)] ^ TE2[b2(a)] ^ TE3[b3(b)] ^ rk[2];
    s[3] = TE0[b0(d)] ^ TE1[b1(a)] ^ TE2[b2(b)] ^ TE3[b3(c)] ^ rk[3];
}

#[inline(always)]
fn enc_final(s: &mut [u32; 4], rk: &[u32; 4]) {
    let (a, b, c, d) = (s[0], s[1], s[2], s[3]);
    s[0] = word(SBOX[b0(a)], SBOX[b1(b)], SBOX[b2(c)], SBOX[b3(d)]) ^ rk[0];
    s[1] = word(SBOX[b0(b)], SBOX[b1(c)], SBOX[b2(d)], SBOX[b3(a)]) ^ rk[1];
    s[2] = word(SBOX[b0(c)], SBOX[b1(d)], SBOX[b2(a)], SBOX[b3(b)]) ^ rk[2];
    s[3] = word(SBOX[b0(d)], SBOX[b1(a)], SBOX[b2(b)], SBOX[b3(c)]) ^ rk[3];
}

#[derive(Clone)]
struct Aes {
    enc_keys: [[u32; 4]; 15],
    rounds: usize,
}

impl Aes {
    fn new(key: &[u8]) -> Option<Self> {
        let nk = match key.len() { 16 => 4, 24 => 6, 32 => 8, _ => return None };
        let rounds = nk + 6;
        let total = 4 * (rounds + 1);
        let mut w = [[0u32; 4]; 15];
        for i in 0..nk { w[i / 4][i % 4] = u32::from_le_bytes(key[i*4..i*4+4].try_into().unwrap()); }
        for i in nk..total {
            let prev = w[(i-1)/4][(i-1)%4];
            let t = if i % nk == 0 {
                aes_sub_word(prev.rotate_right(8)) ^ RCON[i / nk] as u32
            } else if nk > 6 && i % nk == 4 {
                aes_sub_word(prev)
            } else { prev };
            w[i/4][i%4] = w[(i-nk)/4][(i-nk)%4] ^ t;
        }
        let mut enc_keys = [[0u32; 4]; 15];
        enc_keys[..=rounds].copy_from_slice(&w[..=rounds]);
        Some(Self { enc_keys, rounds })
    }

    fn encrypt(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s: [u32; 4] = std::array::from_fn(|i| u32::from_le_bytes(block[i*4..i*4+4].try_into().unwrap()));
        for i in 0..4 { s[i] ^= self.enc_keys[0][i]; }
        for r in 1..self.rounds { enc_round(&mut s, &self.enc_keys[r]); }
        enc_final(&mut s, &self.enc_keys[self.rounds]);
        let mut out = [0u8; 16];
        for i in 0..4 { out[i*4..i*4+4].copy_from_slice(&s[i].to_le_bytes()); }
        out
    }
}

const GHASH_REDUCTION: u128 = 0xe1000_0000_0000_0000_0000_0000_0000_000;

#[inline]
fn ghash_xtime(v: u128) -> u128 { (v >> 1) ^ if v & 1 != 0 { GHASH_REDUCTION } else { 0 } }

struct Ghash { table: [u128; 256] }

impl Ghash {
    fn new(h: &[u8; 16]) -> Self {
        let h = u128::from_be_bytes(*h);
        let mut d = [0u128; 8];
        d[0] = h;
        for i in 1..8 { d[i] = ghash_xtime(d[i-1]); }
        let mut table = [0u128; 256];
        for n in 1..256u16 {
            let mut v = 0u128;
            for p in 0..8 { if n & (1 << p) != 0 { v ^= d[7-p]; } }
            table[n as usize] = v;
        }
        Self { table }
    }

    fn mul(&self, x: u128) -> u128 {
        let mut z = 0u128;
        for i in 0..16 {
            for _ in 0..8 { z = ghash_xtime(z); }
            z ^= self.table[((x >> (8*i)) & 0xff) as usize];
        }
        z
    }

    fn hash(&self, aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut y = 0u128;
        for block in aad.chunks(16).chain(ct.chunks(16)) {
            let mut b = [0u8; 16];
            b[..block.len()].copy_from_slice(block);
            y = self.mul(y ^ u128::from_be_bytes(b));
        }
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lens[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
        self.mul(y ^ u128::from_be_bytes(lens)).to_be_bytes()
    }
}

struct AesGcm { cipher: Aes, ghash: Ghash }

impl AesGcm {
    fn new(key: &[u8]) -> Option<Self> {
        let cipher = Aes::new(key)?;
        let h = cipher.encrypt(&[0u8; 16]);
        Some(Self { cipher, ghash: Ghash::new(&h) })
    }

    fn initial_counter(nonce: &[u8]) -> [u8; 16] {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        j0
    }

    fn crypt(&self, j0: &[u8; 16], input: &[u8]) -> Vec<u8> {
        let mut out = input.to_vec();
        let mut ctr = *j0;
        for chunk in out.chunks_mut(16) {
            for i in (12..16).rev() { ctr[i] = ctr[i].wrapping_add(1); if ctr[i] != 0 { break; } }
            let ks = self.cipher.encrypt(&ctr);
            for (b, k) in chunk.iter_mut().zip(ks.iter()) { *b ^= k; }
        }
        out
    }

    fn encrypt(&self, nonce: &[u8], aad: &[u8], plain: &[u8]) -> (Vec<u8>, [u8; 16]) {
        let j0 = Self::initial_counter(nonce);
        let ct = self.crypt(&j0, plain);
        let mut tag = self.ghash.hash(aad, &ct);
        let mask = self.cipher.encrypt(&j0);
        for i in 0..16 { tag[i] ^= mask[i]; }
        (ct, tag)
    }

    fn decrypt(&self, nonce: &[u8], aad: &[u8], ct: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
        let j0 = Self::initial_counter(nonce);
        let mut expect = self.ghash.hash(aad, ct);
        let mask = self.cipher.encrypt(&j0);
        for i in 0..16 { expect[i] ^= mask[i]; }
        if !constant_time_eq(&expect, tag) { return None; }
        Some(self.crypt(&j0, ct))
    }
}

// ---------------------------------------------------------------------------
// ChaCha20-Poly1305
// ---------------------------------------------------------------------------

const CHACHA_CONST: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

fn chacha_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut st = [0u32; 16];
    st[..4].copy_from_slice(&CHACHA_CONST);
    for i in 0..8 { st[4+i] = u32::from_le_bytes(key[i*4..i*4+4].try_into().unwrap()); }
    st[12] = counter;
    for i in 0..3 { st[13+i] = u32::from_le_bytes(nonce[i*4..i*4+4].try_into().unwrap()); }
    let mut work = st;
    fn qr(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        x[a] = x[a].wrapping_add(x[b]); x[d] ^= x[a]; x[d] = x[d].rotate_left(16);
        x[c] = x[c].wrapping_add(x[d]); x[b] ^= x[c]; x[b] = x[b].rotate_left(12);
        x[a] = x[a].wrapping_add(x[b]); x[d] ^= x[a]; x[d] = x[d].rotate_left(8);
        x[c] = x[c].wrapping_add(x[d]); x[b] ^= x[c]; x[b] = x[b].rotate_left(7);
    }
    for _ in 0..10 {
        qr(&mut work, 0, 4, 8, 12); qr(&mut work, 1, 5, 9, 13);
        qr(&mut work, 2, 6, 10, 14); qr(&mut work, 3, 7, 11, 15);
        qr(&mut work, 0, 5, 10, 15); qr(&mut work, 1, 6, 11, 12);
        qr(&mut work, 2, 7, 8, 13); qr(&mut work, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        let v = work[i].wrapping_add(st[i]);
        out[i*4..i*4+4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

const POLY_MASK: u32 = 0x03ff_ffff;

fn load32(b: &[u8]) -> u32 {
    let mut x = [0u8; 4];
    let n = b.len().min(4);
    x[..n].copy_from_slice(&b[..n]);
    u32::from_le_bytes(x)
}

struct Poly1305 { r: [u32; 5], s: [u32; 5], h: [u32; 5] }

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let r = [
            load32(&key[0..4]) & POLY_MASK,
            (load32(&key[3..7]) >> 2) & POLY_MASK,
            (load32(&key[6..10]) >> 4) & POLY_MASK,
            (load32(&key[9..13]) >> 6) & POLY_MASK,
            (load32(&key[12..16]) >> 8) & POLY_MASK,
        ];
        let s = [
            load32(&key[16..20]) & POLY_MASK,
            (load32(&key[19..23]) >> 2) & POLY_MASK,
            (load32(&key[23..27]) >> 4) & POLY_MASK,
            (load32(&key[27..31]) >> 6) & POLY_MASK,
            (load32(&key[30..32]) >> 8) & POLY_MASK,
        ];
        Self { r, s, h: [0u32; 5] }
    }

    fn add_block(&mut self, block: &[u8]) {
        let mut m = [0u8; 17];
        let n = block.len().min(16);
        m[..n].copy_from_slice(&block[..n]);
        let hibit = if block.len() == 16 { 0u32 } else { 1u32 << 8 };
        let x = [
            load32(&m[0..4]) & POLY_MASK,
            (load32(&m[3..7]) >> 2) & POLY_MASK,
            (load32(&m[6..10]) >> 4) & POLY_MASK,
            (load32(&m[9..13]) >> 6) & POLY_MASK,
            (load32(&m[12..16]) >> 8) | hibit,
        ];
        let mut d = [0u64; 5];
        for i in 0..5 { d[i] = self.h[i] as u64 + x[i] as u64; }
        let mut c = d[0] >> 26; d[0] &= POLY_MASK as u64; d[1] += c;
        c = d[1] >> 26; d[1] &= POLY_MASK as u64; d[2] += c;
        c = d[2] >> 26; d[2] &= POLY_MASK as u64; d[3] += c;
        c = d[3] >> 26; d[3] &= POLY_MASK as u64; d[4] += c;
        c = d[4] >> 26; d[4] &= POLY_MASK as u64; d[0] += c * 5;
        c = d[0] >> 26; d[0] &= POLY_MASK as u64; d[1] += c;

        let r = self.r;
        let s4 = r[4] * 5; let s3 = r[3] * 5; let s2 = r[2] * 5; let s1 = r[1] * 5;
        let mut h = [
            d[0]*r[0] as u64 + d[1]*s4 as u64 + d[2]*s3 as u64 + d[3]*s2 as u64 + d[4]*s1 as u64,
            d[0]*r[1] as u64 + d[1]*r[0] as u64 + d[2]*s4 as u64 + d[3]*s3 as u64 + d[4]*s2 as u64,
            d[0]*r[2] as u64 + d[1]*r[1] as u64 + d[2]*r[0] as u64 + d[3]*s4 as u64 + d[4]*s3 as u64,
            d[0]*r[3] as u64 + d[1]*r[2] as u64 + d[2]*r[1] as u64 + d[3]*r[0] as u64 + d[4]*s4 as u64,
            d[0]*r[4] as u64 + d[1]*r[3] as u64 + d[2]*r[2] as u64 + d[3]*r[1] as u64 + d[4]*r[0] as u64,
        ];
        let mut c = h[0] >> 26; h[0] &= POLY_MASK as u64; h[1] += c;
        c = h[1] >> 26; h[1] &= POLY_MASK as u64; h[2] += c;
        c = h[2] >> 26; h[2] &= POLY_MASK as u64; h[3] += c;
        c = h[3] >> 26; h[3] &= POLY_MASK as u64; h[4] += c;
        c = h[4] >> 26; h[4] &= POLY_MASK as u64; h[0] += c * 5;
        c = h[0] >> 26; h[0] &= POLY_MASK as u64; h[1] += c;
        for i in 0..5 { self.h[i] = h[i] as u32; }
    }

    fn finish(&self) -> [u8; 16] {
        let mut h = self.h;
        let mut c = h[1] >> 26; h[1] &= POLY_MASK; h[2] += c;
        c = h[2] >> 26; h[2] &= POLY_MASK; h[3] += c;
        c = h[3] >> 26; h[3] &= POLY_MASK; h[4] += c;
        c = h[4] >> 26; h[4] &= POLY_MASK; h[0] += c * 5;
        c = h[0] >> 26; h[0] &= POLY_MASK; h[1] += c;

        let mut g = h;
        let mut c = g[0] + 5; g[0] = c & POLY_MASK; c >>= 26;
        g[1] += c; c = g[1] >> 26; g[1] &= POLY_MASK; g[2] += c;
        c = g[2] >> 26; g[2] &= POLY_MASK; g[3] += c;
        c = g[3] >> 26; g[3] &= POLY_MASK; g[4] += c;
        c = g[4] >> 26; g[4] &= POLY_MASK; g[0] += c * 5;
        c = g[0] >> 26; g[0] &= POLY_MASK; g[1] += c;
        if c != 0 { h = g; }

        c = h[0] + self.s[0]; h[0] = c & POLY_MASK; c >>= 26;
        h[1] += c; c = h[1] >> 26; h[1] &= POLY_MASK; h[2] += c;
        c = h[2] >> 26; h[2] &= POLY_MASK; h[3] += c;
        c = h[3] >> 26; h[3] &= POLY_MASK; h[4] += c;
        c = h[4] >> 26; h[4] &= POLY_MASK; h[0] += c * 5;
        c = h[0] >> 26; h[0] &= POLY_MASK; h[1] += c;

        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&(h[0] | (h[1] << 26)).to_le_bytes());
        out[4..8].copy_from_slice(&((h[1] >> 6) | (h[2] << 20)).to_le_bytes());
        out[8..12].copy_from_slice(&((h[2] >> 12) | (h[3] << 14)).to_le_bytes());
        out[12..16].copy_from_slice(&((h[3] >> 18) | (h[4] << 8)).to_le_bytes());
        out
    }
}

fn poly1305_tag(key: &[u8; 32], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut p = Poly1305::new(key);
    for chunk in aad.chunks(16) { p.add_block(chunk); }
    if aad.len() % 16 != 0 { p.add_block(&[]); }
    for chunk in ct.chunks(16) { p.add_block(chunk); }
    if ct.len() % 16 != 0 { p.add_block(&[]); }
    let mut lens = [0u8; 16];
    lens[..8].copy_from_slice(&(aad.len() as u64).to_le_bytes());
    lens[8..].copy_from_slice(&(ct.len() as u64).to_le_bytes());
    p.add_block(&lens);
    p.finish()
}

fn chacha_encrypt(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> (Vec<u8>, [u8; 16]) {
    let poly_key = chacha_block(key, 0, nonce);
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&poly_key[..32]);
    let mut ct = plain.to_vec();
    let mut counter = 1u32;
    for chunk in ct.chunks_mut(64) {
        let ks = chacha_block(key, counter, nonce);
        for (b, k) in chunk.iter_mut().zip(ks.iter()) { *b ^= k; }
        counter += 1;
    }
    (ct.clone(), poly1305_tag(&pk, aad, &ct))
}

fn chacha_decrypt(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    let poly_key = chacha_block(key, 0, nonce);
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&poly_key[..32]);
    let expect = poly1305_tag(&pk, aad, ct);
    if !constant_time_eq(&expect, tag) { return None; }
    let mut plain = ct.to_vec();
    let mut counter = 1u32;
    for chunk in plain.chunks_mut(64) {
        let ks = chacha_block(key, counter, nonce);
        for (b, k) in chunk.iter_mut().zip(ks.iter()) { *b ^= k; }
        counter += 1;
    }
    Some(plain)
}

// ---------------------------------------------------------------------------
// Keys, header protection, packet headers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub enum EncryptionLevel { Initial, ZeroRtt, Handshake, OneRtt }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AeadAlgorithm {
    #[default]
    Aes128Gcm,
    ChaCha20Poly1305,
}

#[derive(Clone, Debug)]
pub struct QuicKeys {
    pub key: Vec<u8>,
    pub iv: [u8; 12],
    pub hp: Vec<u8>,
    pub algorithm: AeadAlgorithm,
}

impl QuicKeys {
    /// Derive key/iv/hp from a traffic secret. Labels use the `quic ` prefix.
    pub fn derive(secret: &[u8], algorithm: AeadAlgorithm) -> Self {
        let key_len = match algorithm { AeadAlgorithm::Aes128Gcm => 16, AeadAlgorithm::ChaCha20Poly1305 => 32 };
        let hp_len = match algorithm { AeadAlgorithm::Aes128Gcm => 16, AeadAlgorithm::ChaCha20Poly1305 => 32 };
        let key = hkdf_expand_label_quic(secret, "key", &[], key_len);
        let iv = hkdf_expand_label_quic(secret, "iv", &[], 12);
        let hp = hkdf_expand_label_quic(secret, "hp", &[], hp_len);
        let mut iv_arr = [0u8; 12];
        iv_arr.copy_from_slice(&iv);
        Self { key, iv: iv_arr, hp, algorithm }
    }

    fn nonce(&self, pn: u64) -> [u8; 12] {
        let mut nonce = self.iv;
        let pn_bytes = pn.to_be_bytes();
        for i in 0..8 { nonce[4+i] ^= pn_bytes[i]; }
        nonce
    }

    fn encrypt(&self, pn: u64, aad: &[u8], plain: &[u8]) -> (Vec<u8>, [u8; 16]) {
        let nonce = self.nonce(pn);
        match self.algorithm {
            AeadAlgorithm::Aes128Gcm => {
                let gcm = AesGcm::new(&self.key).expect("derived key length");
                gcm.encrypt(&nonce, aad, plain)
            }
            AeadAlgorithm::ChaCha20Poly1305 => {
                let mut key = [0u8; 32]; key.copy_from_slice(&self.key);
                let mut nonce_arr = [0u8; 12]; nonce_arr.copy_from_slice(&nonce);
                chacha_encrypt(&key, &nonce_arr, aad, plain)
            }
        }
    }

    fn decrypt(&self, pn: u64, aad: &[u8], ct: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
        let nonce = self.nonce(pn);
        match self.algorithm {
            AeadAlgorithm::Aes128Gcm => {
                let gcm = AesGcm::new(&self.key).expect("derived key length");
                gcm.decrypt(&nonce, aad, ct, tag)
            }
            AeadAlgorithm::ChaCha20Poly1305 => {
                let mut key = [0u8; 32]; key.copy_from_slice(&self.key);
                let mut nonce_arr = [0u8; 12]; nonce_arr.copy_from_slice(&nonce);
                chacha_decrypt(&key, &nonce_arr, aad, ct, tag)
            }
        }
    }

    fn hp_mask(&self, sample: &[u8]) -> [u8; 16] {
        let mut mask = [0u8; 16];
        match self.algorithm {
            AeadAlgorithm::Aes128Gcm => {
                let mut s = [0u8; 16]; s.copy_from_slice(&sample[..16]);
                mask = Aes::new(&self.hp).expect("hp key length").encrypt(&s);
            }
            AeadAlgorithm::ChaCha20Poly1305 => {
                let mut key = [0u8; 32]; key.copy_from_slice(&self.hp);
                let mut nonce = [0u8; 12]; nonce.copy_from_slice(&sample[..12]);
                let counter = u32::from_le_bytes(sample[12..16].try_into().unwrap());
                let block = chacha_block(&key, counter, &nonce);
                mask.copy_from_slice(&block[..16]);
            }
        }
        mask
    }
}

/// Number of low bits of the packet number carried on the wire.
pub fn packet_number_len(pn: u64, largest_acked: u64) -> usize {
    for len in 1..=4u32 {
        let bits = len * 8;
        let half = 1u64 << (bits - 1);
        if pn.wrapping_sub(largest_acked) < half { return len as usize; }
    }
    4
}

/// Recover a full packet number from its truncated value (RFC 9000 App. A.3).
pub fn decode_packet_number(truncated: u64, len: usize, largest: u64) -> u64 {
    let window = 1u64 << (len * 8);
    let half = window / 2;
    let mask = window - 1;
    let candidate = (largest & !mask) | truncated;
    if candidate.wrapping_add(half) <= largest { candidate.wrapping_add(window) }
    else if candidate > largest.wrapping_add(half) && candidate >= window { candidate.wrapping_sub(window) }
    else { candidate }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketType { Initial, ZeroRtt, Handshake, Retry }

impl PacketType {
    fn code(self) -> u8 {
        match self { Self::Initial => 0, Self::ZeroRtt => 1, Self::Handshake => 2, Self::Retry => 3 }
    }
    fn from_code(c: u8) -> Option<Self> {
        match c { 0 => Some(Self::Initial), 1 => Some(Self::ZeroRtt), 2 => Some(Self::Handshake), 3 => Some(Self::Retry), _ => None }
    }
    pub fn level(self) -> EncryptionLevel {
        match self {
            Self::Initial => EncryptionLevel::Initial,
            Self::ZeroRtt => EncryptionLevel::ZeroRtt,
            Self::Handshake | Self::Retry => EncryptionLevel::Handshake,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketHeader {
    Long {
        ty: PacketType,
        version: u32,
        dcid: Vec<u8>,
        scid: Vec<u8>,
        token: Vec<u8>,
        pn: u64,
        pn_len: usize,
    },
    Short { dcid: Vec<u8>, pn: u64, pn_len: usize },
}

impl PacketHeader {
    pub fn pn(&self) -> u64 {
        match self { Self::Long { pn, .. } | Self::Short { pn, .. } => *pn }
    }
    pub fn level(&self) -> EncryptionLevel {
        match self {
            Self::Long { ty, .. } => ty.level(),
            Self::Short { .. } => EncryptionLevel::OneRtt,
        }
    }
}

fn build_aad_with_len(header: &PacketHeader, payload_len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    match header {
        PacketHeader::Long { ty, version, dcid, scid, token, pn, pn_len } => {
            out.push(0x80 | 0x40 | (ty.code() << 4) | ((*pn_len - 1) as u8));
            out.extend_from_slice(&version.to_be_bytes());
            out.push(dcid.len() as u8); out.extend_from_slice(dcid);
            out.push(scid.len() as u8); out.extend_from_slice(scid);
            out.extend_from_slice(&encode_varint(token.len() as u64)); out.extend_from_slice(token);
            out.extend_from_slice(&encode_varint(payload_len as u64));
            let truncated = pn & ((1u64 << (pn_len * 8)) - 1);
            for i in (0..*pn_len).rev() { out.push((truncated >> (8*i)) as u8); }
        }
        PacketHeader::Short { dcid, pn, pn_len } => {
            out.push(0x40 | ((*pn_len - 1) as u8));
            out.extend_from_slice(dcid);
            let truncated = pn & ((1u64 << (pn_len * 8)) - 1);
            for i in (0..*pn_len).rev() { out.push((truncated >> (8*i)) as u8); }
        }
    }
    out
}

/// Encode and protect one QUIC packet. Frames are padded so the sample for
/// header protection is always available.
pub fn encode_packet(header: &PacketHeader, frames: &[u8], keys: &QuicKeys) -> Result<Vec<u8>, H3Error> {
    let pn_len = match header { PacketHeader::Long { pn_len, .. } | PacketHeader::Short { pn_len, .. } => *pn_len };
    if pn_len == 0 || pn_len > 4 { return Err(H3Error::Parse("bad pn length".into())); }
    let mut plain = frames.to_vec();
    if plain.len() + 16 < pn_len + 20 {
        // A PING marks the boundary: trailing PADDING bytes can then be
        // removed without eating genuine zero-valued frame fields.
        plain.push(0x01);
        while plain.len() + 16 < pn_len + 20 { plain.push(0x00); }
    }
    let mut aad = build_aad_with_len(header, plain.len() + 16);
    let pn = header.pn();
    let (mut ct, tag) = keys.encrypt(pn, &aad, &plain);
    ct.extend_from_slice(&tag);
    // `aad` currently ends with the PN bytes; QUIC's header-protection sample
    // starts four bytes after the *first* PN byte, not after the ciphertext.
    let pn_offset = aad.len() - pn_len;
    aad.extend_from_slice(&ct);

    let sample_start = pn_offset + 4;
    if aad.len() < sample_start + 16 { return Err(H3Error::Parse("ciphertext too short for HP sample".into())); }
    let mask = keys.hp_mask(&aad[sample_start..sample_start+16]);
    aad[0] ^= match header {
        PacketHeader::Long { .. } => mask[0] & 0x0f,
        PacketHeader::Short { .. } => mask[0] & 0x1f,
    };
    for i in 0..pn_len { aad[pn_offset + i] ^= mask[1 + i]; }
    Ok(aad)
}

/// Remove header protection and decrypt one QUIC packet.
pub fn decode_packet(buf: &[u8], keys: &QuicKeys, largest_acked: u64) -> Result<(PacketHeader, Vec<u8>), H3Error> {
    if buf.is_empty() { return Err(H3Error::Parse("empty packet".into())); }
    if buf[0] & 0x80 == 0 {
        let dcid_len = 8usize; // synthetic short-header connections use 8-byte DCIDs
        let pn_offset = 1 + dcid_len;
        let sample_start = pn_offset + 4;
        if buf.len() < sample_start + 16 { return Err(H3Error::Parse("short packet too short".into())); }
        let mask = keys.hp_mask(&buf[sample_start..sample_start+16]);
        let mut plain = buf.to_vec();
        plain[0] ^= mask[0] & 0x1f;
        // The PN length lives in the protected bits of the first byte.
        let pn_len = ((plain[0] & 0x03) + 1) as usize;
        if plain.len() < pn_offset + pn_len { return Err(H3Error::Parse("short pn truncated".into())); }
        for i in 0..pn_len { plain[pn_offset+i] ^= mask[1+i]; }
        let truncated = bytes_to_u64(&plain[pn_offset..pn_offset+pn_len]);
        let pn = decode_packet_number(truncated, pn_len, largest_acked);
        let off = pn_offset + pn_len;
        let aad = &plain[..off];
        let body = &plain[off..];
        if body.len() < 16 { return Err(H3Error::Parse("missing AEAD tag".into())); }
        let payload = keys.decrypt(pn, aad, &body[..body.len()-16], &body[body.len()-16..])
            .ok_or_else(|| H3Error::Crypto("AEAD authentication failed".into()))?;
        let payload = strip_padding(&payload);
        Ok((PacketHeader::Short { dcid: plain[1..1+dcid_len].to_vec(), pn, pn_len }, payload))
    } else {
        if buf.len() < 7 { return Err(H3Error::Parse("long header truncated".into())); }
        if buf[0] & 0x40 == 0 { return Err(H3Error::Parse("fixed bit not set".into())); }
        let ty = PacketType::from_code((buf[0] >> 4) & 0x03).ok_or_else(|| H3Error::Parse("bad packet type".into()))?;
        let version = u32::from_be_bytes(buf[1..5].try_into().unwrap());
        let dcid_len = buf[5] as usize;
        let mut off = 6 + dcid_len;
        if off >= buf.len() { return Err(H3Error::Parse("long dcid truncated".into())); }
        let dcid = buf[6..off].to_vec();
        let scid_len = buf[off] as usize; off += 1;
        if off + scid_len > buf.len() { return Err(H3Error::Parse("long scid truncated".into())); }
        let scid = buf[off..off+scid_len].to_vec(); off += scid_len;
        let (token_len, n) = decode_varint(&buf[off..])?; off += n;
        let token_len = token_len as usize;
        if off + token_len > buf.len() { return Err(H3Error::Parse("token truncated".into())); }
        let token = buf[off..off+token_len].to_vec(); off += token_len;
        if off >= buf.len() { return Err(H3Error::Parse("length missing".into())); }
        let (_len, n) = decode_varint(&buf[off..])?; off += n;
        let pn_offset = off;
        let sample_start = pn_offset + 4;
        if buf.len() < sample_start + 16 { return Err(H3Error::Parse("long packet too short".into())); }
        let mask = keys.hp_mask(&buf[sample_start..sample_start+16]);
        let mut plain = buf.to_vec();
        plain[0] ^= mask[0] & 0x0f;
        let pn_len = ((plain[0] & 0x03) + 1) as usize;
        if pn_offset + pn_len > plain.len() { return Err(H3Error::Parse("pn truncated".into())); }
        for i in 0..pn_len { plain[pn_offset+i] ^= mask[1+i]; }
        let truncated = bytes_to_u64(&plain[pn_offset..pn_offset+pn_len]);
        let pn = decode_packet_number(truncated, pn_len, largest_acked);
        let off = pn_offset + pn_len;
        let aad = &plain[..off];
        let body = &plain[off..];
        if body.len() < 16 { return Err(H3Error::Parse("missing AEAD tag".into())); }
        let payload = keys.decrypt(pn, aad, &body[..body.len()-16], &body[body.len()-16..])
            .ok_or_else(|| H3Error::Crypto("AEAD authentication failed".into()))?;
        let payload = strip_padding(&payload);
        Ok((PacketHeader::Long { ty, version, dcid, scid, token, pn, pn_len }, payload))
    }
}

/// Drop the PADDING frames the encoder inserted to make the HP sample valid.
fn strip_padding(mut frames: &[u8]) -> Vec<u8> {
    while frames.last() == Some(&0x00) { frames = &frames[..frames.len()-1]; }
    frames.to_vec()
}

fn bytes_to_u64(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for x in b { v = (v << 8) | *x as u64; }
    v
}

// ---------------------------------------------------------------------------
// QUIC frames
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuicFrame {
    Padding,
    Ping,
    Ack { largest: u64, delay: u64, ranges: Vec<(u64, u64)> },
    Crypto { offset: u64, data: Vec<u8> },
    Stream { id: u64, offset: u64, fin: bool, data: Vec<u8> },
    MaxData(u64),
    MaxStreamData { id: u64, limit: u64 },
    MaxStreams { bidirectional: bool, limit: u64 },
    DataBlocked(u64),
    StreamDataBlocked { id: u64, limit: u64 },
    ConnectionClose { code: u64, reason: Vec<u8> },
    HandshakeDone,
    Unknown(u64),
}

impl QuicFrame {
    pub fn retransmittable(&self) -> bool {
        matches!(self, Self::Stream { .. } | Self::Crypto { .. })
    }
    pub fn ack_eliciting(&self) -> bool { !matches!(self, Self::Padding | Self::Ack { .. }) }
}

fn push_varint(out: &mut Vec<u8>, v: u64) { out.extend_from_slice(&encode_varint(v)); }

pub fn encode_quic_frame(frame: &QuicFrame) -> Vec<u8> {
    let mut out = Vec::new();
    match frame {
        QuicFrame::Padding => out.push(0x00),
        QuicFrame::Ping => out.push(0x01),
        QuicFrame::Ack { largest, delay, ranges } => {
            out.push(0x02); push_varint(&mut out, *largest); push_varint(&mut out, *delay);
            push_varint(&mut out, ranges.len() as u64);
            if let Some((gap, len)) = ranges.first() {
                push_varint(&mut out, *gap); push_varint(&mut out, *len);
            }
            for (gap, len) in ranges.iter().skip(1) { push_varint(&mut out, *gap); push_varint(&mut out, *len); }
        }
        QuicFrame::Crypto { offset, data } => {
            out.push(0x06); push_varint(&mut out, *offset); push_varint(&mut out, data.len() as u64);
            out.extend_from_slice(data);
        }
        QuicFrame::Stream { id, offset, fin, data } => {
            let mut ty = 0x08;
            if *fin { ty |= 0x01; }
            if *offset > 0 { ty |= 0x04; }
            if !data.is_empty() { ty |= 0x02; }
            out.push(ty); push_varint(&mut out, *id);
            if *offset > 0 { push_varint(&mut out, *offset); }
            if !data.is_empty() { push_varint(&mut out, data.len() as u64); }
            out.extend_from_slice(data);
        }
        QuicFrame::MaxData(v) => { out.push(0x10); push_varint(&mut out, *v); }
        QuicFrame::MaxStreamData { id, limit } => {
            out.push(0x11); push_varint(&mut out, *id); push_varint(&mut out, *limit);
        }
        QuicFrame::MaxStreams { bidirectional, limit } => {
            out.push(if *bidirectional { 0x12 } else { 0x13 }); push_varint(&mut out, *limit);
        }
        QuicFrame::DataBlocked(v) => { out.push(0x14); push_varint(&mut out, *v); }
        QuicFrame::StreamDataBlocked { id, limit } => {
            out.push(0x15); push_varint(&mut out, *id); push_varint(&mut out, *limit);
        }
        QuicFrame::ConnectionClose { code, reason } => {
            out.push(0x1c); push_varint(&mut out, *code); push_varint(&mut out, 0);
            push_varint(&mut out, reason.len() as u64); out.extend_from_slice(reason);
        }
        QuicFrame::HandshakeDone => out.push(0x1e),
        QuicFrame::Unknown(t) => push_varint(&mut out, *t),
    }
    out
}

pub fn decode_quic_frames(buf: &[u8]) -> Result<Vec<QuicFrame>, H3Error> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off < buf.len() {
        if buf[off] == 0x00 { out.push(QuicFrame::Padding); off += 1; continue; }
        let (ty, n) = decode_varint(&buf[off..])?; off += n;
        let take = |off: &mut usize| -> Result<u64, H3Error> {
            let (v, n) = decode_varint(&buf[*off..])?; *off += n; Ok(v)
        };
        match ty {
            0x01 => out.push(QuicFrame::Ping),
            0x02 => {
                let largest = take(&mut off)?; let delay = take(&mut off)?;
                let count = take(&mut off)? as usize;
                let mut ranges = Vec::with_capacity(count);
                for i in 0..count {
                    let gap = take(&mut off)?; let len = take(&mut off)?;
                    if i == 0 && gap == 0 && len == 0 { break; }
                    ranges.push((gap, len));
                }
                out.push(QuicFrame::Ack { largest, delay, ranges });
            }
            0x06 => {
                let offset = take(&mut off)?; let len = take(&mut off)? as usize;
                if off + len > buf.len() { return Err(H3Error::Parse("CRYPTO truncated".into())); }
                out.push(QuicFrame::Crypto { offset, data: buf[off..off+len].to_vec() }); off += len;
            }
            0x08..=0x0f => {
                let t = ty as u8; let fin = t & 0x01 != 0; let has_off = t & 0x04 != 0; let has_len = t & 0x02 != 0;
                let id = take(&mut off)?; let offset = if has_off { take(&mut off)? } else { 0 };
                let len = if has_len { take(&mut off)? as usize } else { buf.len() - off };
                if off + len > buf.len() { return Err(H3Error::Parse("STREAM truncated".into())); }
                out.push(QuicFrame::Stream { id, offset, fin, data: buf[off..off+len].to_vec() }); off += len;
            }
            0x10 => out.push(QuicFrame::MaxData(take(&mut off)?)),
            0x11 => out.push(QuicFrame::MaxStreamData { id: take(&mut off)?, limit: take(&mut off)? }),
            0x12 => out.push(QuicFrame::MaxStreams { bidirectional: true, limit: take(&mut off)? }),
            0x13 => out.push(QuicFrame::MaxStreams { bidirectional: false, limit: take(&mut off)? }),
            0x14 => out.push(QuicFrame::DataBlocked(take(&mut off)?)),
            0x15 => out.push(QuicFrame::StreamDataBlocked { id: take(&mut off)?, limit: take(&mut off)? }),
            0x1c | 0x1d => {
                let code = take(&mut off)?; let _frame_type = take(&mut off)?; let len = take(&mut off)? as usize;
                if off + len > buf.len() { return Err(H3Error::Parse("CONNECTION_CLOSE truncated".into())); }
                out.push(QuicFrame::ConnectionClose { code, reason: buf[off..off+len].to_vec() }); off += len;
            }
            0x1e => out.push(QuicFrame::HandshakeDone),
            _ => out.push(QuicFrame::Unknown(ty)),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// HTTP/3 frames
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H3Frame {
    Data(Vec<u8>),
    Headers(Vec<u8>),
    CancelPush(u64),
    Settings(Vec<(u64, u64)>),
    PushPromise { push_id: u64, field_section: Vec<u8> },
    GoAway(u64),
    MaxPushId(u64),
    Unknown { ty: u64, payload: Vec<u8> },
}

pub fn encode_h3_frame(frame: &H3Frame) -> Vec<u8> {
    let (ty, payload) = match frame {
        H3Frame::Data(d) => (0x0000u64, d.clone()),
        H3Frame::Headers(d) => (0x0001, d.clone()),
        H3Frame::CancelPush(id) => (0x0003, encode_varint(*id)),
        H3Frame::Settings(s) => {
            let mut p = Vec::new();
            for (id, v) in s { push_varint(&mut p, *id); push_varint(&mut p, *v); }
            (0x0004, p)
        }
        H3Frame::PushPromise { push_id, field_section } => {
            let mut p = encode_varint(*push_id); p.extend_from_slice(field_section); (0x0005, p)
        }
        H3Frame::GoAway(id) => (0x0007, encode_varint(*id)),
        H3Frame::MaxPushId(id) => (0x000d, encode_varint(*id)),
        H3Frame::Unknown { ty, payload } => (*ty, payload.clone()),
    };
    let mut out = encode_varint(ty);
    out.extend_from_slice(&encode_varint(payload.len() as u64));
    out.extend_from_slice(&payload);
    out
}

pub fn decode_h3_frames(buf: &[u8]) -> Result<Vec<H3Frame>, H3Error> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off < buf.len() {
        let (ty, n) = decode_varint(&buf[off..])?; off += n;
        let (len, n) = decode_varint(&buf[off..])?; off += n;
        let len = len as usize;
        if off + len > buf.len() { return Err(H3Error::Parse("H3 frame payload truncated".into())); }
        let p = &buf[off..off+len]; off += len;
        out.push(match ty {
            0x0000 => H3Frame::Data(p.to_vec()),
            0x0001 => H3Frame::Headers(p.to_vec()),
            0x0003 => H3Frame::CancelPush(decode_varint(p)?.0),
            0x0004 => {
                let mut s = Vec::new(); let mut i = 0;
                while i < p.len() {
                    let (id, n1) = decode_varint(&p[i..])?; i += n1;
                    let (v, n2) = decode_varint(&p[i..])?; i += n2;
                    s.push((id, v));
                }
                H3Frame::Settings(s)
            }
            0x0005 => {
                let (id, n) = decode_varint(p)?;
                H3Frame::PushPromise { push_id: id, field_section: p[n..].to_vec() }
            }
            0x0007 => H3Frame::GoAway(decode_varint(p)?.0),
            0x000d => H3Frame::MaxPushId(decode_varint(p)?.0),
            _ => H3Frame::Unknown { ty, payload: p.to_vec() },
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// QPACK
// ---------------------------------------------------------------------------

/// RFC 9204 Appendix A — the indices this implementation uses for indexed
/// and name-referenced static field lines.
pub static QPACK_STATIC: [(&str, &str); 27] = [
    (":authority", ""), (":path", "/"), ("age", "0"),
    ("content-disposition", ""), ("content-length", "0"), ("content-type", ""),
    ("etag", ""), ("if-modified-since", ""), ("if-none-match", ""),
    ("last-modified", ""), ("link", ""), ("location", ""), ("range", ""),
    ("referer", ""), ("set-cookie", ""), (":method", "CONNECT"),
    (":method", "DELETE"), (":method", "GET"), (":method", "HEAD"),
    (":method", "OPTIONS"), (":method", "POST"), (":method", "PUT"),
    (":scheme", "http"), (":scheme", "https"), (":status", "103"),
    (":status", "200"), (":status", "404"),
];

fn prefixed_int(first: u8, prefix_bits: u8, max_prefix: u64, buf: &[u8], off: &mut usize) -> Result<u64, H3Error> {
    let mask = (1u8 << prefix_bits) - 1;
    let mut value = (first & mask) as u64;
    if value < max_prefix { return Ok(value); }
    value = max_prefix;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*off).ok_or_else(|| H3Error::Parse("prefixed int truncated".into()))?;
        *off += 1;
        value = value.checked_add(((b & 0x7f) as u64) << shift)
            .ok_or_else(|| H3Error::Parse("prefixed int overflow".into()))?;
        if b & 0x80 == 0 { break; }
        shift += 7;
        if shift > 56 { return Err(H3Error::Parse("prefixed int too long".into())); }
    }
    Ok(value)
}

fn encode_prefixed_int(out: &mut Vec<u8>, prefix_bits: u8, prefix: u8, value: u64) {
    let max = (1u64 << prefix_bits) - 1;
    if value < max { out.push(prefix | value as u8); return; }
    out.push(prefix | max as u8);
    let mut v = value - max;
    while v >= 128 { out.push((v as u8 & 0x7f) | 0x80); v >>= 7; }
    out.push(v as u8);
}

fn encode_string(out: &mut Vec<u8>, s: &str) {
    encode_prefixed_int(out, 7, 0, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn decode_string(buf: &[u8], off: &mut usize) -> Result<String, H3Error> {
    let b = *buf.get(*off).ok_or_else(|| H3Error::Parse("string truncated".into()))?;
    *off += 1;
    if b & 0x80 != 0 { return Err(H3Error::Parse("QPACK Huffman not supported".into())); }
    let mut len = (b & 0x7f) as usize;
    if len == 0x7f {
        let mut shift = 0;
        loop {
            let c = *buf.get(*off).ok_or_else(|| H3Error::Parse("string length truncated".into()))?;
            *off += 1;
            len = len.checked_add(((c & 0x7f) as usize) << shift)
                .ok_or_else(|| H3Error::Parse("string length overflow".into()))?;
            if c & 0x80 == 0 { break; }
            shift += 7;
        }
    }
    if *off + len > buf.len() { return Err(H3Error::Parse("string payload truncated".into())); }
    let s = String::from_utf8_lossy(&buf[*off..*off+len]).into_owned();
    *off += len;
    Ok(s)
}

/// N-bit prefixed string literal without the Huffman flag (used by QPACK
/// encoder-stream instructions).
fn encode_string_n(out: &mut Vec<u8>, bits: u8, prefix: u8, s: &str) {
    encode_prefixed_int(out, bits, prefix, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn decode_string_n(buf: &[u8], off: &mut usize, first: u8, bits: u8, max_prefix: u64) -> Result<String, H3Error> {
    let len = prefixed_int(first, bits, max_prefix, buf, off)? as usize;
    if *off + len > buf.len() { return Err(H3Error::Parse("string payload truncated".into())); }
    let s = String::from_utf8_lossy(&buf[*off..*off+len]).into_owned();
    *off += len;
    Ok(s)
}

/// QPACK encoder/decoder pair with a small dynamic table. Field sections use
/// only static references and literals, so they never block on table sync;
/// dynamic table instructions are still emitted and consumed on the streams.
#[derive(Clone, Debug)]
pub struct Qpack {
    pub max_capacity: u64,
    pub capacity: u64,
    pub entries: VecDeque<(String, String)>,
    pub insert_count: u64,
    pub dropping_count: u64,
    pub known_received: u64,
    pub encoder_stream: Vec<u8>,
    pub decoder_stream: Vec<u8>,
}

impl Default for Qpack {
    fn default() -> Self { Self::new() }
}

impl Qpack {
    pub fn new() -> Self {
        Self { max_capacity: 0, capacity: 0, entries: VecDeque::new(), insert_count: 0,
               dropping_count: 0, known_received: 0, encoder_stream: Vec::new(), decoder_stream: Vec::new() }
    }

    pub fn set_max_capacity(&mut self, capacity: u64) { self.max_capacity = capacity; }

    pub fn set_capacity(&mut self, capacity: u64) -> Result<(), H3Error> {
        if capacity > self.max_capacity { return Err(H3Error::Parse("QPACK capacity exceeds peer limit".into())); }
        self.capacity = capacity;
        encode_prefixed_int(&mut self.encoder_stream, 5, 0x20, capacity);
        self.evict_to(capacity);
        Ok(())
    }

    fn entry_size(name: &str, value: &str) -> u64 { name.len() as u64 + value.len() as u64 + 32 }

    fn evict_to(&mut self, capacity: u64) {
        while self.entries.iter().map(|(n,v)| Self::entry_size(n,v)).sum::<u64>() > capacity {
            if self.entries.pop_back().is_none() { break; }
            self.dropping_count += 1;
        }
    }

    pub fn insert(&mut self, name: &str, value: &str) -> Result<u64, H3Error> {
        let size = Self::entry_size(name, value);
        if size > self.capacity { return Err(H3Error::Parse("QPACK entry exceeds capacity".into())); }
        self.evict_to(self.capacity.saturating_sub(size));
        self.entries.push_front((name.to_string(), value.to_string()));
        let index = self.insert_count;
        self.insert_count += 1;
        encode_string_n(&mut self.encoder_stream, 6, 0x40, name);
        encode_string(&mut self.encoder_stream, value);
        Ok(index)
    }

    /// Encode a field section. Static indexed/name references are used where
    /// possible; the returned block starts with Required Insert Count and Base.
    pub fn encode_field_section(&self, fields: &[(String, String)]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_prefixed_int(&mut out, 8, 0, 0); // Required Insert Count
        out.push(0x00); // Base: S=0, Delta Base=0
        for (name, value) in fields {
            if let Some(idx) = QPACK_STATIC.iter().position(|(n, v)| *n == name.as_str() && *v == value.as_str()) {
                // Indexed field line: '1' pattern, T=1 for the static table.
                encode_prefixed_int(&mut out, 6, 0xc0, idx as u64);
            } else if let Some(idx) = QPACK_STATIC.iter().position(|(n, _)| *n == name.as_str()) {
                encode_prefixed_int(&mut out, 4, 0x50, idx as u64); // 01 N=0 T=1
                encode_string(&mut out, value);
            } else {
                encode_prefixed_int(&mut out, 3, 0x20, name.len() as u64); // 001 N=0
                out.extend_from_slice(name.as_bytes());
                encode_string(&mut out, value);
            }
        }
        out
    }

    pub fn decode_field_section(&self, buf: &[u8]) -> Result<Vec<(String, String)>, H3Error> {
        let mut off = 0usize;
        let b = *buf.first().ok_or_else(|| H3Error::Parse("empty field section".into()))?;
        off += 1;
        let required = prefixed_int(b, 7, 0x7f, buf, &mut off)?;
        if required > self.insert_count { return Err(H3Error::Parse("QPACK blocked field section".into())); }
        let sb = *buf.get(off).ok_or_else(|| H3Error::Parse("missing Base".into()))?;
        off += 1;
        let delta = prefixed_int(sb, 7, 0x7f, buf, &mut off)?;
        let base = if sb & 0x80 == 0 { required + delta } else { required.checked_sub(delta + 1)
            .ok_or_else(|| H3Error::Parse("negative QPACK Base".into()))? };
        let mut fields = Vec::new();
        while off < buf.len() {
            let first = buf[off]; off += 1;
            if first & 0x80 != 0 {
                let idx = prefixed_int(first, 6, 0x3f, buf, &mut off)?;
                let (name, value) = if first & 0x40 != 0 {
                    let entry = *QPACK_STATIC.get(idx as usize).ok_or_else(|| H3Error::Parse("bad static index".into()))?;
                    (entry.0.to_string(), entry.1.to_string())
                } else {
                    let abs = base.checked_sub(1 + idx).ok_or_else(|| H3Error::Parse("bad dynamic index".into()))?;
                    let entry = self.dynamic_entry(abs)?;
                    (entry.0.clone(), entry.1.clone())
                };
                fields.push((name, value));
            } else if first & 0xc0 == 0x40 {
                // Literal with name reference: 01 N T idx(4+)
                let static_ref = first & 0x10 != 0;
                let idx = prefixed_int(first, 4, 0x0f, buf, &mut off)?;
                let name = if static_ref {
                    QPACK_STATIC.get(idx as usize).ok_or_else(|| H3Error::Parse("bad static name index".into()))?.0.to_string()
                } else {
                    let abs = base.checked_sub(1 + idx).ok_or_else(|| H3Error::Parse("bad dynamic name index".into()))?;
                    self.dynamic_entry(abs)?.0.to_string()
                };
                fields.push((name, decode_string(buf, &mut off)?));
            } else if first & 0xe0 == 0x20 {
                // Literal with literal name: 001 N H name-len(3+)
                let name_len = prefixed_int(first, 3, 0x07, buf, &mut off)? as usize;
                if off + name_len > buf.len() { return Err(H3Error::Parse("QPACK name truncated".into())); }
                let name = String::from_utf8_lossy(&buf[off..off+name_len]).into_owned(); off += name_len;
                fields.push((name, decode_string(buf, &mut off)?));
            } else if first & 0xf0 == 0x10 {
                // Indexed post-base: 0001 idx(4+)
                let idx = prefixed_int(first, 4, 0x0f, buf, &mut off)?;
                let abs = base.checked_add(idx).ok_or_else(|| H3Error::Parse("post-base overflow".into()))?;
                let entry = self.dynamic_entry(abs)?;
                fields.push((entry.0.to_string(), entry.1.to_string()));
            } else if first & 0xf0 == 0x00 {
                // Literal with post-base name: 0000 N idx(3+)
                let idx = prefixed_int(first, 3, 0x07, buf, &mut off)?;
                let abs = base.checked_add(idx).ok_or_else(|| H3Error::Parse("post-base overflow".into()))?;
                let name = self.dynamic_entry(abs)?.0.to_string();
                fields.push((name, decode_string(buf, &mut off)?));
            } else {
                return Err(H3Error::Parse("unknown QPACK representation".into()));
            }
        }
        Ok(fields)
    }

    fn dynamic_entry(&self, abs: u64) -> Result<&(String, String), H3Error> {
        let idx = abs.checked_sub(self.dropping_count)
            .and_then(|v| self.entries.len().checked_sub(1).and_then(|last| if v <= last as u64 { Some(v as usize) } else { None }))
            .ok_or_else(|| H3Error::Parse("QPACK dynamic entry unavailable".into()))?;
        self.entries.get(idx).ok_or_else(|| H3Error::Parse("QPACK dynamic entry unavailable".into()))
    }

    pub fn feed_encoder_stream(&mut self, bytes: &[u8]) -> Result<(), H3Error> {
        let mut off = 0usize;
        while off < bytes.len() {
            let first = bytes[off]; off += 1;
            if first & 0xe0 == 0x20 {
                let cap = prefixed_int(first, 5, 0x1f, bytes, &mut off)?;
                self.capacity = cap; self.evict_to(cap);
            } else if first & 0xc0 == 0x40 {
                let name = decode_string_n(bytes, &mut off, first, 6, 0x3f)?;
                let value = decode_string(bytes, &mut off)?;
                self.insert(&name, &value)?;
                // This feed is used on the decoder side: do not re-emit.
                self.encoder_stream.clear();
            } else if first & 0x80 != 0 {
                let static_ref = first & 0x40 != 0;
                let idx = prefixed_int(first, 6, 0x3f, bytes, &mut off)?;
                let name = if static_ref {
                    QPACK_STATIC.get(idx as usize).ok_or_else(|| H3Error::Parse("bad static name".into()))?.0.to_string()
                } else {
                    let abs = self.insert_count.checked_sub(1 + idx)
                        .ok_or_else(|| H3Error::Parse("bad dynamic name".into()))?;
                    self.dynamic_entry(abs)?.0.to_string()
                };
                let value = decode_string(bytes, &mut off)?;
                self.insert(&name, &value)?;
                self.encoder_stream.clear();
            } else {
                return Err(H3Error::Parse("unknown QPACK encoder instruction".into()));
            }
        }
        Ok(())
    }

    pub fn feed_decoder_stream(&mut self, bytes: &[u8]) -> Result<(), H3Error> {
        let mut off = 0usize;
        while off < bytes.len() {
            let first = bytes[off]; off += 1;
            if first & 0x80 != 0 {
                let _stream = prefixed_int(first, 7, 0x7f, bytes, &mut off)?;
                self.known_received = self.known_received.max(self.insert_count);
            } else if first & 0xc0 == 0x40 {
                let _stream = prefixed_int(first, 6, 0x3f, bytes, &mut off)?;
            } else {
                let inc = prefixed_int(first, 6, 0x3f, bytes, &mut off)?;
                self.known_received = self.known_received.saturating_add(inc).min(self.insert_count);
            }
        }
        Ok(())
    }

    pub fn acknowledge_section(&mut self, stream_id: u64) {
        encode_prefixed_int(&mut self.decoder_stream, 7, 0x80, stream_id);
        self.known_received = self.known_received.max(self.insert_count);
    }

    pub fn acknowledge_inserts(&mut self, count: u64) {
        if count == 0 { return; }
        encode_prefixed_int(&mut self.decoder_stream, 6, 0x00, count);
        self.known_received = self.known_received.saturating_add(count).min(self.insert_count);
    }
}

// ---------------------------------------------------------------------------
// Flow control, congestion, loss recovery
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct FlowControl {
    pub max_data: u64,
    pub data_sent: u64,
    pub stream_limits: HashMap<u64, u64>,
    pub stream_sent: HashMap<u64, u64>,
    pub recv_max: u64,
    pub recv_next: u64,
    pub stream_recv: HashMap<u64, u64>,
    pub update_threshold: u64,
}

impl Default for FlowControl {
    fn default() -> Self {
        Self { max_data: 1 << 20, data_sent: 0, stream_limits: HashMap::new(), stream_sent: HashMap::new(),
               recv_max: 1 << 20, recv_next: 0, stream_recv: HashMap::new(), update_threshold: 1 << 18 }
    }
}

impl FlowControl {
    pub fn can_send(&self, stream: u64, len: usize) -> bool {
        let len = len as u64;
        let stream_limit = self.stream_limits.get(&stream).copied().unwrap_or(self.max_data);
        let stream_used = self.stream_sent.get(&stream).copied().unwrap_or(0);
        self.data_sent.saturating_add(len) <= self.max_data &&
            stream_used.saturating_add(len) <= stream_limit
    }

    pub fn on_send(&mut self, stream: u64, len: usize) {
        let len = len as u64;
        self.data_sent += len;
        *self.stream_sent.entry(stream).or_insert(0) += len;
    }

    pub fn on_receive(&mut self, stream: u64, offset: u64, len: usize) -> Vec<QuicFrame> {
        let end = offset + len as u64;
        let mut frames = Vec::new();
        if end > self.recv_next { self.recv_next = end; }
        let consumed = self.stream_recv.entry(stream).or_insert(0);
        if end > *consumed { *consumed = end; }
        if self.recv_next + self.update_threshold > self.recv_max {
            self.recv_max += self.update_threshold;
            frames.push(QuicFrame::MaxData(self.recv_max));
        }
        if *self.stream_recv.get(&stream).unwrap_or(&0) + self.update_threshold >
            self.stream_limits.get(&stream).copied().unwrap_or(self.recv_max) {
            let limit = *self.stream_recv.get(&stream).unwrap_or(&0) + self.update_threshold;
            self.stream_limits.insert(stream, limit);
            frames.push(QuicFrame::MaxStreamData { id: stream, limit });
        }
        frames
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CongestionAlgorithm { Reno, Cubic }

#[derive(Clone, Debug)]
pub struct Congestion {
    pub algorithm: CongestionAlgorithm,
    pub cwnd: u64,
    pub ssthresh: u64,
    pub bytes_in_flight: u64,
    pub rtt: Duration,
    pub min_rtt: Duration,
    pub recovery_start: Option<Instant>,
    pub w_max: f64,
}

impl Congestion {
    pub fn new(algorithm: CongestionAlgorithm) -> Self {
        Self { algorithm, cwnd: 10 * 1452, ssthresh: u64::MAX, bytes_in_flight: 0,
               rtt: Duration::from_millis(100), min_rtt: Duration::from_millis(100),
               recovery_start: None, w_max: 10.0 }
    }

    pub fn available(&self) -> u64 { self.cwnd.saturating_sub(self.bytes_in_flight) }

    pub fn on_send(&mut self, bytes: usize, now: Instant) {
        self.bytes_in_flight += bytes as u64;
        if self.recovery_start.is_none() { self.recovery_start = Some(now); }
    }

    pub fn on_rtt(&mut self, rtt: Duration) {
        self.rtt = self.rtt.mul_f64(0.875) + rtt.mul_f64(0.125);
        if rtt < self.min_rtt { self.min_rtt = rtt; }
    }

    pub fn on_ack(&mut self, bytes: usize, now: Instant) {
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(bytes as u64);
        if let Some(start) = self.recovery_start {
            if now.duration_since(start) >= self.rtt { self.recovery_start = None; }
        }
        if self.recovery_start.is_some() { return; }
        if self.cwnd < self.ssthresh {
            self.cwnd = self.cwnd.saturating_add(bytes as u64);
        } else {
            let inc = (1452u64 * 1452).max(1) / self.cwnd.max(1) * bytes as u64;
            self.cwnd = self.cwnd.saturating_add(inc.max(1));
        }
        self.update_cubic(now);
    }

    fn update_cubic(&mut self, now: Instant) {
        if self.algorithm != CongestionAlgorithm::Cubic { return; }
        let Some(start) = self.recovery_start else { return; };
        let t = now.duration_since(start).as_secs_f64();
        let k = (self.w_max.max(1.0) / 2.0).cbrt();
        let cube = 0.4 * (t - k).powi(3) + self.w_max;
        self.cwnd = (cube.max(1.0) * 1452.0) as u64;
    }

    pub fn on_loss(&mut self, now: Instant) {
        self.ssthresh = (self.cwnd / 2).max(2 * 1452);
        self.cwnd = self.ssthresh;
        self.w_max = self.cwnd as f64 / 1452.0;
        self.recovery_start = Some(now);
    }
}

#[derive(Clone, Debug)]
struct SentPacket {
    pn: u64,
    level: EncryptionLevel,
    time: Instant,
    bytes: usize,
    acked: bool,
    frames: Vec<QuicFrame>,
}

// ---------------------------------------------------------------------------
// TLS adapter (agent I owns ferrum-tls; this is the only integration point)
// ---------------------------------------------------------------------------

/// Traffic secrets supplied by `ferrum-tls`. Values are 32-byte traffic
/// secrets; this module performs HKDF-Expand-Label with the `quic ` prefix.
#[derive(Clone, Debug, Default)]
pub struct QuicSecrets {
    pub initial: Option<[u8; 32]>,
    pub handshake: Option<[u8; 32]>,
    pub one_rtt: Option<[u8; 32]>,
    pub early: Option<[u8; 32]>,
    pub algorithm: AeadAlgorithm,
}

/// Adapter to agent I's API. Enable `ferrum-tls-quic` once
/// `ferrum_tls::export_quic_secrets() -> Option<ferrum_tls::QuicSecrets>` with
/// fields `initial`, `handshake`, `one_rtt: Option<[u8; 32]>` is published.
/// Until then this returns `None` and callers inject secrets with
/// [`H3Connection::install_secrets`].
pub fn tls_quic_secrets() -> Option<QuicSecrets> {
    #[cfg(feature = "ferrum-tls-quic")]
    {
        let s = ferrum_tls::export_quic_secrets()?;
        Some(QuicSecrets {
            initial: s.initial,
            handshake: s.handshake,
            one_rtt: s.one_rtt,
            early: s.early,
            algorithm: AeadAlgorithm::Aes128Gcm,
        })
    }
    #[cfg(not(feature = "ferrum-tls-quic"))]
    { None }
}

// ---------------------------------------------------------------------------
// H3Connection
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum H3Event {
    Crypto { level: EncryptionLevel, data: Vec<u8> },
    Headers { stream: u64, fields: Vec<(String, String)> },
    Data { stream: u64, data: Vec<u8> },
    GoAway { push_id: u64 },
    HandshakeDone,
    EarlyDataRejected { replayed: usize },
    ConnectionClose { code: u64, reason: String },
    Ack { pn: u64 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamKind {
    #[default]
    Bidirectional,
    Unidirectional,
}

#[derive(Clone, Debug, Default)]
struct StreamState {
    kind: StreamKind,
    fin_rx: bool,
    data_rx: Vec<u8>,
    header_bytes: Vec<u8>,
}

pub struct H3Connection {
    pub socket: UdpSocket,
    pub peer: Option<SocketAddr>,
    pub dcid: Vec<u8>,
    pub scid: Vec<u8>,
    keys: HashMap<EncryptionLevel, QuicKeys>,
    pub tx_pn: u64,
    pub rx_largest: u64,
    sent: VecDeque<SentPacket>,
    pub congestion: Congestion,
    pub flow: FlowControl,
    pub qpack: Qpack,
    pub streams: HashMap<u64, StreamState>,
    pub next_bidi: u64,
    pub next_uni: u64,
    pub early_data_pending: Vec<(u64, Vec<u8>)>,
    pub early_rejected: bool,
    pub handshake_done: bool,
    events: VecDeque<H3Event>,
}

impl H3Connection {
    pub fn bind(addr: SocketAddr, algorithm: CongestionAlgorithm) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_read_timeout(Some(Duration::from_millis(20)))?;
        Ok(Self {
            socket, peer: None,
            dcid: (0..8).map(|i| i as u8).collect(),
            scid: (0..8).map(|i| 0x80 | i as u8).collect(),
            keys: HashMap::new(), tx_pn: 0, rx_largest: 0, sent: VecDeque::new(),
            congestion: Congestion::new(algorithm), flow: FlowControl::default(), qpack: Qpack::new(),
            streams: HashMap::new(), next_bidi: 0, next_uni: 2, early_data_pending: Vec::new(),
            early_rejected: false, handshake_done: false, events: VecDeque::new(),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> { self.socket.local_addr() }
    pub fn connect(&mut self, peer: SocketAddr) { self.peer = Some(peer); }
    pub fn set_dcid(&mut self, dcid: Vec<u8>) { self.dcid = dcid; }
    pub fn set_scid(&mut self, scid: Vec<u8>) { self.scid = scid; }

    pub fn install_secrets(&mut self, secrets: QuicSecrets) {
        if let Some(s) = secrets.initial {
            self.keys.insert(EncryptionLevel::Initial, QuicKeys::derive(&s, secrets.algorithm));
        }
        if let Some(s) = secrets.handshake {
            self.keys.insert(EncryptionLevel::Handshake, QuicKeys::derive(&s, secrets.algorithm));
        }
        if let Some(s) = secrets.one_rtt {
            self.keys.insert(EncryptionLevel::OneRtt, QuicKeys::derive(&s, secrets.algorithm));
        }
        if let Some(s) = secrets.early {
            self.keys.insert(EncryptionLevel::ZeroRtt, QuicKeys::derive(&s, secrets.algorithm));
        }
    }

    pub fn has_keys(&self, level: EncryptionLevel) -> bool { self.keys.contains_key(&level) }

    /// Crypto data produced by agent I's TLS handshake, sent as CRYPTO frames.
    pub fn inject_crypto(&mut self, level: EncryptionLevel, data: Vec<u8>) -> Result<(), H3Error> {
        self.send_frames(level, vec![QuicFrame::Crypto { offset: 0, data }])
    }

    /// Open the next client-initiated bidirectional stream (0, 4, 8, ...).
    pub fn open_bidirectional(&mut self) -> u64 {
        let id = self.next_bidi; self.next_bidi += 4;
        self.streams.insert(id, StreamState { kind: StreamKind::Bidirectional, ..Default::default() });
        id
    }

    pub fn open_unidirectional(&mut self) -> u64 {
        let id = self.next_uni; self.next_uni += 4;
        self.streams.insert(id, StreamState { kind: StreamKind::Unidirectional, ..Default::default() });
        id
    }

    pub fn send_request(&mut self, stream: u64, headers: &[(String, String)], body: Option<&[u8]>) -> Result<(), H3Error> {
        let mut payload = encode_h3_frame(&H3Frame::Headers(self.qpack.encode_field_section(headers)));
        if let Some(b) = body { payload.extend_from_slice(&encode_h3_frame(&H3Frame::Data(b.to_vec()))); }
        if !self.flow.can_send(stream, payload.len()) {
            return Err(H3Error::FlowControl("stream or connection window exhausted".into()));
        }
        self.flow.on_send(stream, payload.len());
        self.send_frames(EncryptionLevel::OneRtt, vec![QuicFrame::Stream { id: stream, offset: 0, fin: body.is_none(), data: payload }])
    }

    pub fn send_goaway(&mut self, push_id: u64) -> Result<(), H3Error> {
        let payload = encode_h3_frame(&H3Frame::GoAway(push_id));
        self.send_frames(EncryptionLevel::OneRtt, vec![QuicFrame::Stream { id: 3, offset: 0, fin: false, data: payload }])
    }

    pub fn send_settings(&mut self, settings: Vec<(u64, u64)>) -> Result<(), H3Error> {
        let payload = encode_h3_frame(&H3Frame::Settings(settings));
        self.send_frames(EncryptionLevel::OneRtt, vec![QuicFrame::Stream { id: 3, offset: 0, fin: false, data: payload }])
    }

    /// Queue 0-RTT early data. If 0-RTT is later rejected it is replayed on
    /// 1-RTT keys by [`H3Connection::on_handshake_done`].
    pub fn send_early_data(&mut self, stream: u64, data: Vec<u8>) -> Result<(), H3Error> {
        if !self.keys.contains_key(&EncryptionLevel::ZeroRtt) { return Err(H3Error::NoKeys(EncryptionLevel::ZeroRtt)); }
        self.early_data_pending.push((stream, data.clone()));
        self.send_frames(EncryptionLevel::ZeroRtt, vec![QuicFrame::Stream { id: stream, offset: 0, fin: false, data }])
    }

    pub fn on_handshake_done(&mut self) -> Result<usize, H3Error> {
        self.handshake_done = true;
        if !self.early_rejected { self.early_rejected = true; }
        let replayed = self.early_data_pending.len();
        if replayed > 0 {
            let pending = std::mem::take(&mut self.early_data_pending);
            for (stream, data) in pending {
                self.send_frames(EncryptionLevel::OneRtt,
                    vec![QuicFrame::Stream { id: stream, offset: 0, fin: false, data }])?;
            }
            self.events.push_back(H3Event::EarlyDataRejected { replayed });
        }
        Ok(replayed)
    }

    pub fn send_frames(&mut self, level: EncryptionLevel, frames: Vec<QuicFrame>) -> Result<(), H3Error> {
        let peer = self.peer.ok_or(H3Error::NoPeer)?;
        let keys = self.keys.get(&level).ok_or(H3Error::NoKeys(level))?.clone();
        let mut bytes = Vec::new();
        for f in &frames { bytes.extend_from_slice(&encode_quic_frame(f)); }
        let size = bytes.len() + 40;
        if size as u64 > self.congestion.available() { return Err(H3Error::Parse("congestion window full".into())); }
        let pn = self.tx_pn; self.tx_pn += 1;
        let pn_len = packet_number_len(pn, self.rx_largest);
        let header = if level == EncryptionLevel::OneRtt {
            PacketHeader::Short { dcid: self.dcid.clone(), pn, pn_len }
        } else {
            let ty = match level {
                EncryptionLevel::Initial => PacketType::Initial,
                EncryptionLevel::ZeroRtt => PacketType::ZeroRtt,
                EncryptionLevel::Handshake => PacketType::Handshake,
                EncryptionLevel::OneRtt => unreachable!(),
            };
            PacketHeader::Long { ty, version: QUIC_VERSION_1, dcid: self.dcid.clone(),
                                 scid: self.scid.clone(), token: Vec::new(), pn, pn_len }
        };
        let packet = encode_packet(&header, &bytes, &keys)?;
        self.socket.send_to(&packet, peer)?;
        let now = Instant::now();
        self.congestion.on_send(packet.len(), now);
        self.sent.push_back(SentPacket { pn, level, time: now, bytes: packet.len(), acked: false, frames });
        Ok(())
    }

    /// Receive and process a single UDP datagram. Returns the number of frames.
    pub fn recv_packet(&mut self) -> Result<usize, H3Error> {
        let mut buf = [0u8; 65535];
        let (n, _from) = match self.socket.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut buf = &buf[..n];
        let mut count = 0;
        while !buf.is_empty() {
            let first = buf[0];
            let keys_level = if first & 0x80 != 0 {
                PacketType::from_code((first >> 4) & 0x03).map(|t| t.level())
            } else { Some(EncryptionLevel::OneRtt) };
            let level = keys_level.ok_or_else(|| H3Error::Parse("bad packet type".into()))?;
            let keys = self.keys.get(&level).ok_or(H3Error::NoKeys(level))?.clone();
            // Datagrams may coalesce packets; decode one at a time using the
            // length field for long headers, or the whole remainder for short.
            let slice = if first & 0x80 != 0 {
                let mut off = 1usize;
                let dcid_len = *buf.get(off).ok_or_else(|| H3Error::Parse("dcid len".into()))? as usize; off += 1 + dcid_len;
                let scid_len = *buf.get(off).ok_or_else(|| H3Error::Parse("scid len".into()))? as usize; off += 1 + scid_len;
                let (token_len, k) = decode_varint(&buf[off..])?; off += k + token_len as usize;
                let (len, k) = decode_varint(&buf[off..])?; off += k;
                let total = off + len as usize;
                if total > buf.len() { return Err(H3Error::Parse("coalesced packet truncated".into())); }
                &buf[..total]
            } else { buf };
            let (header, payload) = decode_packet(slice, &keys, self.rx_largest)?;
            let pn = header.pn();
            if pn > self.rx_largest { self.rx_largest = pn; }
            let frames = decode_quic_frames(&payload)?;
            count += frames.len();
            self.process_frames(level, pn, &frames);
            buf = &buf[slice.len()..];
        }
        Ok(count)
    }

    fn process_frames(&mut self, level: EncryptionLevel, pn: u64, frames: &[QuicFrame]) {
        for frame in frames {
            match frame {
                QuicFrame::Ack { largest, ranges, .. } => {
                    self.events.push_back(H3Event::Ack { pn: *largest });
                    self.on_ack(*largest, ranges);
                }
                QuicFrame::Crypto { data, .. } => {
                    self.events.push_back(H3Event::Crypto { level, data: data.clone() });
                }
                QuicFrame::Stream { id, data, fin, .. } => {
                    let updates = self.flow.on_receive(*id, 0, data.len());
                    for f in updates { let _ = self.send_frames(EncryptionLevel::OneRtt, vec![f]); }
                    let h3 = decode_h3_frames(data).unwrap_or_default();
                    for f in h3 {
                        match f {
                            H3Frame::Headers(p) => {
                                if let Ok(fields) = self.qpack.decode_field_section(&p) {
                                    self.events.push_back(H3Event::Headers { stream: *id, fields });
                                }
                            }
                            H3Frame::Data(d) => self.events.push_back(H3Event::Data { stream: *id, data: d }),
                            H3Frame::GoAway(p) => self.events.push_back(H3Event::GoAway { push_id: p }),
                            _ => {}
                        }
                    }
                    let entry = self.streams.entry(*id).or_insert(StreamState::default());
                    if *fin { entry.fin_rx = true; }
                    self.qpack.acknowledge_section(*id);
                }
                QuicFrame::MaxData(limit) => { self.flow.max_data = *limit; }
                QuicFrame::MaxStreamData { id, limit } => { self.flow.stream_limits.insert(*id, *limit); }
                QuicFrame::HandshakeDone => {
                    let _ = self.on_handshake_done();
                    self.events.push_back(H3Event::HandshakeDone);
                }
                QuicFrame::ConnectionClose { code, reason } => {
                    self.events.push_back(H3Event::ConnectionClose {
                        code: *code, reason: String::from_utf8_lossy(reason).into_owned(),
                    });
                }
                _ => {}
            }
        }
        let _ = pn;
    }

    fn on_ack(&mut self, largest: u64, ranges: &[(u64, u64)]) {
        let now = Instant::now();
        // Empty ACK range means "everything up to largest". Otherwise decode
        // the ACK blocks from largest downwards.
        let mut acked_pns: Vec<u64> = Vec::new();
        let empty = ranges.is_empty() || (ranges.len() == 1 && ranges[0] == (0, 0));
        if empty {
            for pn in 0..=largest { acked_pns.push(pn); }
        } else {
            let mut current = largest;
            for (i, (gap, len)) in ranges.iter().enumerate() {
                if i > 0 { current = current.saturating_sub(gap + 1); }
                for k in 0..*len {
                    if let Some(pn) = current.checked_sub(k) { acked_pns.push(pn); }
                }
                current = current.saturating_sub(*len);
            }
        }
        let mut lost = Vec::new();
        for p in self.sent.iter_mut() {
            if acked_pns.contains(&p.pn) && !p.acked {
                p.acked = true;
                self.congestion.on_ack(p.bytes, now);
            } else if !p.acked && p.pn + 2 <= largest {
                lost.push(p.pn);
            }
        }
        if !lost.is_empty() {
            self.congestion.on_loss(now);
            let mut requeue: HashMap<EncryptionLevel, Vec<QuicFrame>> = HashMap::new();
            self.sent.retain(|p| {
                if lost.contains(&p.pn) {
                    let pending = requeue.entry(p.level).or_default();
                    pending.extend(p.frames.iter().filter(|f| f.retransmittable()).cloned());
                    self.congestion.bytes_in_flight = self.congestion.bytes_in_flight.saturating_sub(p.bytes as u64);
                    false
                } else { true }
            });
            for (level, frames) in requeue {
                if !frames.is_empty() { let _ = self.send_frames(level, frames); }
            }
        }
    }

    /// Receive until no datagrams are pending; drain all pending events.
    pub fn poll(&mut self) -> Vec<H3Event> {
        while self.recv_packet().unwrap_or(0) > 0 {}
        self.events.drain(..).collect()
    }

    pub fn take_crypto(&mut self, level: EncryptionLevel) -> Option<Vec<u8>> {
        let mut found = None;
        self.events.retain(|e| {
            if let H3Event::Crypto { level: l, data } = e {
                if *l == level && found.is_none() { found = Some(data.clone()); return false; }
            }
            true
        });
        found
    }
}
