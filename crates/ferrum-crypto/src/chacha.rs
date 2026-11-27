//! ChaCha20-Poly1305 AEAD (RFC 8439), from scratch.

use crate::kdf::constant_time_eq;

const CONST: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];
const LIMB: u64 = 0x3ff_ffff;

#[inline(always)]
fn qr(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]); s[d] ^= s[a]; s[d] = s[d].rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]); s[b] ^= s[c]; s[b] = s[b].rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]); s[d] ^= s[a]; s[d] = s[d].rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]); s[b] ^= s[c]; s[b] = s[b].rotate_left(7);
}

// 8 quarter-rounds = one full column + diagonal round. Unrolled, no loop overhead.
macro_rules! double_round {
    ($s:ident) => {
        qr(&mut $s, 0, 4, 8, 12); qr(&mut $s, 1, 5, 9, 13);
        qr(&mut $s, 2, 6, 10, 14); qr(&mut $s, 3, 7, 11, 15);
        qr(&mut $s, 0, 5, 10, 15); qr(&mut $s, 1, 6, 11, 12);
        qr(&mut $s, 2, 7, 8, 13); qr(&mut $s, 3, 4, 9, 14);
    };
}

#[inline]
fn key_words(key: &[u8; 32]) -> [u32; 8] {
    std::array::from_fn(|i| u32::from_le_bytes(key[i*4..i*4+4].try_into().unwrap()))
}

#[inline]
fn nonce_words(nonce: &[u8; 12]) -> [u32; 3] {
    std::array::from_fn(|i| u32::from_le_bytes(nonce[i*4..i*4+4].try_into().unwrap()))
}

#[inline]
fn block_words(k: &[u32; 8], counter: u32, n: &[u32; 3]) -> [u8; 64] {
    let mut s = [0u32; 16];
    s[..4].copy_from_slice(&CONST);
    s[4..12].copy_from_slice(k);
    s[12] = counter;
    s[13..16].copy_from_slice(n);
    let init = s;
    double_round!(s); double_round!(s); double_round!(s); double_round!(s); double_round!(s);
    double_round!(s); double_round!(s); double_round!(s); double_round!(s); double_round!(s);
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[i*4..i*4+4].copy_from_slice(&s[i].wrapping_add(init[i]).to_le_bytes());
    }
    out
}

#[allow(dead_code)] // reserved: parallel ChaCha blocks
fn block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    block_words(&key_words(key), counter, &nonce_words(nonce))
}

fn load32(b: &[u8]) -> u32 { u32::from_le_bytes(b[..4].try_into().unwrap()) }

// Streaming Poly1305: no copy of aad/ct into a scratch MAC buffer.
struct Poly1305 {
    r: [u64; 5],
    r5: [u64; 4], // r[1..5] * 5
    h: [u64; 5],
    buf: [u8; 16],
    buf_len: usize,
    s: u128,
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let r = [
            (load32(&key[0..4]) & 0x3ff_ffff) as u64,
            ((load32(&key[3..7]) >> 2) & 0x3ff_ff03) as u64,
            ((load32(&key[6..10]) >> 4) & 0x3ff_c0ff) as u64,
            ((load32(&key[9..13]) >> 6) & 0x3f0_3fff) as u64,
            ((load32(&key[12..16]) >> 8) & 0x00f_ffff) as u64,
        ];
        let r5 = [r[1]*5, r[2]*5, r[3]*5, r[4]*5];
        Self {
            r, r5, h: [0; 5], buf: [0; 16], buf_len: 0,
            s: u128::from_le_bytes(key[16..32].try_into().unwrap()),
        }
    }

    #[inline]
    fn absorb(&mut self, data: &[u8]) {
        let n = data.len();
        debug_assert!(n > 0 && n <= 16);
        let mut v = [0u8; 16];
        v[..n].copy_from_slice(data);
        let mut x = u128::from_le_bytes(v);
        if n < 16 { x |= 1u128 << (8 * n); } // appended 0x01 byte
        let m = LIMB as u128;
        self.h[0] += (x & m) as u64;
        self.h[1] += ((x >> 26) & m) as u64;
        self.h[2] += ((x >> 52) & m) as u64;
        self.h[3] += ((x >> 78) & m) as u64;
        self.h[4] += ((x >> 104) & m) as u64 | if n == 16 { 1 << 24 } else { 0 };

        let (h, r, r5) = (&self.h, &self.r, &self.r5);
        let d0 = h[0]*r[0]  + h[1]*r5[3] + h[2]*r5[2] + h[3]*r5[1] + h[4]*r5[0];
        let d1 = h[0]*r[1]  + h[1]*r[0]  + h[2]*r5[3] + h[3]*r5[2] + h[4]*r5[1];
        let d2 = h[0]*r[2]  + h[1]*r[1]  + h[2]*r[0]  + h[3]*r5[3] + h[4]*r5[2];
        let d3 = h[0]*r[3]  + h[1]*r[2]  + h[2]*r[1]  + h[3]*r[0]  + h[4]*r5[3];
        let d4 = h[0]*r[4]  + h[1]*r[3]  + h[2]*r[2]  + h[3]*r[1]  + h[4]*r[0];

        let mut c = d0 >> 26; self.h[0] = d0 & LIMB;
        let d1 = d1 + c; c = d1 >> 26; self.h[1] = d1 & LIMB;
        let d2 = d2 + c; c = d2 >> 26; self.h[2] = d2 & LIMB;
        let d3 = d3 + c; c = d3 >> 26; self.h[3] = d3 & LIMB;
        let d4 = d4 + c; c = d4 >> 26; self.h[4] = d4 & LIMB;
        self.h[0] += c * 5;
        c = self.h[0] >> 26; self.h[0] &= LIMB; self.h[1] += c;
        c = self.h[1] >> 26; self.h[1] &= LIMB; self.h[2] += c;
        c = self.h[2] >> 26; self.h[2] &= LIMB; self.h[3] += c;
        c = self.h[3] >> 26; self.h[3] &= LIMB; self.h[4] += c;
        c = self.h[4] >> 26; self.h[4] &= LIMB; self.h[0] += c * 5;
        c = self.h[0] >> 26; self.h[0] &= LIMB; self.h[1] += c;
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.buf_len != 0 {
            let take = (16 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 16 {
                let full = self.buf;
                self.absorb(&full);
                self.buf_len = 0;
            }
        }
        while data.len() >= 16 {
            let mut b = [0u8; 16];
            b.copy_from_slice(&data[..16]);
            self.absorb(&b);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    // RFC 8439 §2.8: pad aad/ct with zeros to a full 16-byte block.
    fn pad_to_block(&mut self) {
        if self.buf_len != 0 {
            let mut full = [0u8; 16];
            full[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            self.absorb(&full);
            self.buf_len = 0;
        }
    }

    // Terminator for a raw message: append 0x01 after the partial block.
    fn finish_block(&mut self) {
        if self.buf_len != 0 {
            let n = self.buf_len;
            let b = self.buf;
            self.absorb(&b[..n]);
            self.buf_len = 0;
        }
    }

    fn finish(&mut self) -> [u8; 16] {
        self.finish_block();
        let h = &mut self.h;
        let mut c = h[1] >> 26; h[1] &= LIMB; h[2] += c;
        c = h[2] >> 26; h[2] &= LIMB; h[3] += c;
        c = h[3] >> 26; h[3] &= LIMB; h[4] += c;
        c = h[4] >> 26; h[4] &= LIMB; h[0] += c * 5;
        c = h[0] >> 26; h[0] &= LIMB; h[1] += c;
        // Tag = (acc + s) mod 2^128 (not mod p).
        let value = h[0] as u128
            | ((h[1] as u128) << 26)
            | ((h[2] as u128) << 52)
            | ((h[3] as u128) << 78)
            | ((h[4] as u128) << 104);
        value.wrapping_add(self.s).to_le_bytes()
    }
}

fn tag(mac: &mut Poly1305, aad: &[u8], ct: &[u8]) -> [u8; 16] {
    mac.update(aad);
    mac.pad_to_block();
    mac.update(ct);
    mac.pad_to_block();
    mac.update(&(aad.len() as u64).to_le_bytes());
    mac.update(&(ct.len() as u64).to_le_bytes());
    mac.finish()
}

#[derive(Clone)]
pub struct ChaCha20Poly1305([u32; 8]);
impl ChaCha20Poly1305 {
    pub fn new(key: &[u8; 32]) -> Self { Self(key_words(key)) }

    fn crypt(&self, nonce: &[u32; 3], counter: u32, data: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; data.len()];
        let mut ctr = counter;
        for (chunk, dst) in data.chunks(64).zip(out.chunks_mut(64)) {
            let ks = block_words(&self.0, ctr, nonce);
            for (d, (b, k)) in dst.iter_mut().zip(chunk.iter().zip(ks.iter())) {
                *d = b ^ k;
            }
            ctr = ctr.wrapping_add(1);
        }
        out
    }

    pub fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], pt: &[u8], tag_out: &mut [u8; 16]) -> Vec<u8> {
        let n = nonce_words(nonce);
        let poly_key: [u8; 32] = block_words(&self.0, 0, &n)[..32].try_into().unwrap();
        let ct = self.crypt(&n, 1, pt);
        let mut mac = Poly1305::new(&poly_key);
        *tag_out = tag(&mut mac, aad, &ct);
        ct
    }

    pub fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8], expected: &[u8; 16]) -> Option<Vec<u8>> {
        let n = nonce_words(nonce);
        let poly_key: [u8; 32] = block_words(&self.0, 0, &n)[..32].try_into().unwrap();
        let mut mac = Poly1305::new(&poly_key);
        if !constant_time_eq(&tag(&mut mac, aad, ct), expected) { return None; }
        Some(self.crypt(&n, 1, ct))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::sha256::hex;
    #[test]
    fn rfc8439_chacha_block() {
        let key = hex_decode("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
        let nonce = hex_decode("000000000000004a00000000").unwrap();
        let mut k = [0u8; 32]; k.copy_from_slice(&key);
        let mut n = [0u8; 12]; n.copy_from_slice(&nonce);
        assert_eq!(hex(&block(&k, 1, &n)),
            "224f51f3401bd9e12fde276fb8631ded8c131f823d2c06e27e4fcaec9ef3cf788a3b0aa372600a92b57974cded2b9334794cba40c63e34cdea212c4cf07d41b7");
    }
    #[test]
    fn rfc8439_poly1305() {
        let key = hex_decode("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b").unwrap();
        let mut k = [0u8; 32]; k.copy_from_slice(&key);
        let mut mac = Poly1305::new(&k);
        mac.update(b"Cryptographic Forum Research Group");
        assert_eq!(hex(&mac.finish()), "a8061dc1305136c6c22b8baf0c0127a9");
    }
    #[test]
    fn rfc8439_aead() {
        let key = hex_decode("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f").unwrap();
        let nonce = hex_decode("070000004041424344454647").unwrap();
        let aad = hex_decode("50515253c0c1c2c3c4c5c6c7").unwrap();
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let mut k = [0u8; 32]; k.copy_from_slice(&key);
        let mut n = [0u8; 12]; n.copy_from_slice(&nonce);
        let cipher = ChaCha20Poly1305::new(&k);
        let mut tag = [0u8; 16];
        let ct = cipher.encrypt(&n, &aad, pt, &mut tag);
        assert_eq!([ct.clone(), tag.to_vec()].concat(), hex_decode("d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b61161ae10b594f09e26a7e902ecbd0600691").unwrap());
        assert_eq!(cipher.decrypt(&n, &aad, &ct, &tag).unwrap(), pt);
    }
    #[test]
    fn aead_roundtrip() {
        let c = ChaCha20Poly1305::new(&[7u8; 32]);
        let nonce = [1u8; 12];
        let mut tag = [0u8; 16];
        let ct = c.encrypt(&nonce, b"aad", b"secret message", &mut tag);
        assert_eq!(c.decrypt(&nonce, b"aad", &ct, &tag).unwrap(), b"secret message");
        tag[0] ^= 1;
        assert!(c.decrypt(&nonce, b"aad", &ct, &tag).is_none());
    }
    #[test]
    fn padding_edge_vectors() {
        // Cross-checked against cryptography 50 ChaCha20Poly1305.
        let k: [u8; 32] = std::array::from_fn(|i| 0x80u8 + i as u8);
        let n = hex_decode("070000004041424344454647").unwrap();
        let mut nonce = [0u8; 12]; nonce.copy_from_slice(&n);
        let cipher = ChaCha20Poly1305::new(&k);
        for (al, pl, expected) in [
            (0usize, 0usize, "a0784d7a4716f3feb4f64e7f4b39bf04"),
            (16, 0, "2d0c00740a061359e3d2df3ba77aede0"),
            (16, 16, "dd562d362b744c4b0d0283601f71166d"),
            (17, 33, "79af80d61d66059b7f84cf8302b36766"),
        ] {
            let aad: Vec<u8> = (0..al).map(|i| ((i * 7 + 3) & 255) as u8).collect();
            let pt: Vec<u8> = (0..pl).map(|i| ((i * 11 + 5) & 255) as u8).collect();
            let mut tag = [0u8; 16];
            let ct = cipher.encrypt(&nonce, &aad, &pt, &mut tag);
            assert_eq!(hex(&tag), expected);
            assert_eq!(cipher.decrypt(&nonce, &aad, &ct, &tag).unwrap(), pt);
        }
    }
}
