//! ChaCha20-Poly1305 AEAD (RFC 8439), from scratch.

use crate::kdf::constant_time_eq;

const CONST: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

fn qr(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]); s[d] ^= s[a]; s[d] = s[d].rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]); s[b] ^= s[c]; s[b] = s[b].rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]); s[d] ^= s[a]; s[d] = s[d].rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]); s[b] ^= s[c]; s[b] = s[b].rotate_left(7);
}

fn block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let k: [u32; 8] = std::array::from_fn(|i| u32::from_le_bytes(key[i*4..i*4+4].try_into().unwrap()));
    let n: [u32; 3] = std::array::from_fn(|i| u32::from_le_bytes(nonce[i*4..i*4+4].try_into().unwrap()));
    let mut s = [0u32; 16];
    s[..4].copy_from_slice(&CONST);
    s[4..12].copy_from_slice(&k);
    s[12] = counter;
    s[13..16].copy_from_slice(&n);
    let init = s;
    for _ in 0..10 {
        qr(&mut s, 0, 4, 8, 12); qr(&mut s, 1, 5, 9, 13); qr(&mut s, 2, 6, 10, 14); qr(&mut s, 3, 7, 11, 15);
        qr(&mut s, 0, 5, 10, 15); qr(&mut s, 1, 6, 11, 12); qr(&mut s, 2, 7, 8, 13); qr(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 { out[i*4..i*4+4].copy_from_slice(&s[i].wrapping_add(init[i]).to_le_bytes()); }
    out
}

fn load32(b: &[u8]) -> u32 { u32::from_le_bytes(b[..4].try_into().unwrap()) }

fn poly1305(msg: &[u8], key: &[u8; 32]) -> [u8; 16] {
    let r0 = load32(&key[0..4]) & 0x3ff_ffff;
    let r1 = (load32(&key[3..7]) >> 2) & 0x3ff_f803;
    let r2 = (load32(&key[6..10]) >> 4) & 0x3fc_0fff;
    let r3 = (load32(&key[9..13]) >> 6) & 0x3f0_3fff;
    let r4 = (load32(&key[12..16]) >> 8) & 0x00f_ffff;
    let s0 = load32(&key[16..20]);
    let s1 = load32(&key[20..24]);
    let s2 = load32(&key[24..28]);
    let s3 = load32(&key[28..32]);
    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let mut pos = 0;
    while pos < msg.len() {
        let n = (msg.len() - pos).min(16);
        let full = n == 16;
        let mut b = [0u8; 17];
        b[..n].copy_from_slice(&msg[pos..pos+n]);
        b[n] = 1;
        h0 += load32(&b[0..4]) & 0x3ff_ffff;
        h1 += (load32(&b[3..7]) >> 2) & 0x3ff_ffff;
        h2 += (load32(&b[6..10]) >> 4) & 0x3ff_ffff;
        h3 += (load32(&b[9..13]) >> 6) & 0x3ff_ffff;
        h4 += (load32(&b[13..17]) >> 8) | if full { 1 << 24 } else { 0 };
        // h *= r mod 2^130-5; five radix-2^26 limbs, two partial products per limb.
        let (d0, d1, d2, d3, d4, d5, d6, d7, d8) = (
            (h0 as u64 * r0 as u64) + (h1 as u64 * (r4 << 2) as u64) + (h2 as u64 * (r3 << 2) as u64) + (h3 as u64 * (r2 << 2) as u64) + (h4 as u64 * (r1 << 2) as u64),
            (h0 as u64 * r1 as u64) + (h1 as u64 * r0 as u64) + (h2 as u64 * (r4 << 2) as u64) + (h3 as u64 * (r3 << 2) as u64) + (h4 as u64 * (r2 << 2) as u64),
            (h0 as u64 * r2 as u64) + (h1 as u64 * r1 as u64) + (h2 as u64 * r0 as u64) + (h3 as u64 * (r4 << 2) as u64) + (h4 as u64 * (r3 << 2) as u64),
            (h0 as u64 * r3 as u64) + (h1 as u64 * r2 as u64) + (h2 as u64 * r1 as u64) + (h3 as u64 * r0 as u64) + (h4 as u64 * (r4 << 2) as u64),
            (h0 as u64 * r4 as u64) + (h1 as u64 * r3 as u64) + (h2 as u64 * r2 as u64) + (h3 as u64 * r1 as u64) + (h4 as u64 * r0 as u64),
            h1 as u64 * r4 as u64 + h2 as u64 * r3 as u64 + h3 as u64 * r2 as u64 + h4 as u64 * r1 as u64,
            h2 as u64 * r4 as u64 + h3 as u64 * r3 as u64 + h4 as u64 * r2 as u64,
            h3 as u64 * r4 as u64 + h4 as u64 * r3 as u64,
            h4 as u64 * r4 as u64,
        );
        let mut c = d0 >> 26;
        h0 = (d0 & 0x3ff_ffff) as u32;
        let d1 = d1 + c; c = d1 >> 26; h1 = (d1 & 0x3ff_ffff) as u32;
        let d2 = d2 + c; c = d2 >> 26; h2 = (d2 & 0x3ff_ffff) as u32;
        let d3 = d3 + c; c = d3 >> 26; h3 = (d3 & 0x3ff_ffff) as u32;
        let d4 = d4 + c; c = d4 >> 26; h4 = (d4 & 0x3ff_ffff) as u32;
        let d5 = d5 + c; c = d5 >> 26;
        let d6 = d6 + c; c = d6 >> 26;
        let d7 = d7 + c; c = d7 >> 26;
        let d8 = d8 + c;
        h0 = (h0 as u64 + c * 5) as u32;
        let g = h0 >> 26; h0 &= 0x3ff_ffff;
        h1 += g as u32; let g = h1 >> 26; h1 &= 0x3ff_ffff;
        h2 += g as u32; let g = h2 >> 26; h2 &= 0x3ff_ffff;
        h3 += g as u32; let g = h3 >> 26; h3 &= 0x3ff_ffff;
        h4 += g as u32; let g = h4 >> 26; h4 &= 0x3ff_ffff;
        h0 += g * 5;
        pos += n;
    }
    let mut g = h0 >> 26; h0 &= 0x3ff_ffff;
    h1 += g; g = h1 >> 26; h1 &= 0x3ff_ffff;
    h2 += g; g = h2 >> 26; h2 &= 0x3ff_ffff;
    h3 += g; g = h3 >> 26; h3 &= 0x3ff_ffff;
    h4 += g; g = h4 >> 26; h4 &= 0x3ff_ffff;
    h0 += g * 5;
    g = h0 >> 26; h0 &= 0x3ff_ffff;
    h1 += g; g = h1 >> 26; h1 &= 0x3ff_ffff;
    h2 += g;
    let f = (1u64 << 26) - 5;
    let mut a0 = h0 as u64 + 5; if a0 >= f { a0 -= f; }
    let mut a1 = h1 as u64 + s0 as u64; if a1 >= f { a1 -= f; }
    let mut a2 = h2 as u64 + s1 as u64; if a2 >= f { a2 -= f; }
    let mut a3 = h3 as u64 + s2 as u64; if a3 >= f { a3 -= f; }
    let mut a4 = h4 as u64 + s3 as u64; if a4 >= f { a4 -= f; }
    let mut c = a0 >> 26; a0 &= 0x3ff_ffff;
    a1 += c; c = a1 >> 26; a1 &= 0x3ff_ffff;
    a2 += c; c = a2 >> 26; a2 &= 0x3ff_ffff;
    a3 += c; c = a3 >> 26; a3 &= 0x3ff_ffff;
    a4 += c; c = a4 >> 26; a4 &= 0x3ff_ffff;
    a0 += c * 5; c = a0 >> 26; a0 &= 0x3ff_ffff;
    a1 += c;
    let mut out = [0u8; 16];
    let t = ((a0) | (a1 << 26)) as u32;
    out[0..4].copy_from_slice(&t.to_le_bytes());
    let t = ((a1 >> 6) | (a2 << 20)) as u32;
    out[4..8].copy_from_slice(&t.to_le_bytes());
    let t = ((a2 >> 12) | (a3 << 14)) as u32;
    out[8..12].copy_from_slice(&t.to_le_bytes());
    let t = ((a3 >> 18) | (a4 << 8)) as u32;
    out[12..16].copy_from_slice(&t.to_le_bytes());
    out
}

#[derive(Clone)]
pub struct ChaCha20Poly1305([u8; 32]);
impl ChaCha20Poly1305 {
    pub fn new(key: &[u8; 32]) -> Self { Self(*key) }
    fn crypt(&self, nonce: &[u8; 12], counter: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        let mut ctr = counter;
        for chunk in data.chunks(64) {
            let ks = block(&self.0, ctr, nonce);
            for (i, &b) in chunk.iter().enumerate() { out.push(b ^ ks[i]); }
            ctr += 1;
        }
        out
    }
    pub fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], pt: &[u8], tag: &mut [u8; 16]) -> Vec<u8> {
        let poly_key: [u8; 32] = block(&self.0, 0, nonce)[..32].try_into().unwrap();
        let ct = self.crypt(nonce, 1, pt);
        let mut mac_data = Vec::with_capacity(aad.len() + 16 + ct.len() + 16);
        mac_data.extend_from_slice(aad);
        while mac_data.len() % 16 != 0 { mac_data.push(0); }
        mac_data.extend_from_slice(&ct);
        while mac_data.len() % 16 != 0 { mac_data.push(0); }
        mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
        mac_data.extend_from_slice(&(ct.len() as u64).to_le_bytes());
        *tag = poly1305(&mac_data, &poly_key);
        ct
    }
    pub fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8], tag: &[u8; 16]) -> Option<Vec<u8>> {
        let poly_key: [u8; 32] = block(&self.0, 0, nonce)[..32].try_into().unwrap();
        let mut mac_data = Vec::with_capacity(aad.len() + ct.len() + 32);
        mac_data.extend_from_slice(aad);
        while mac_data.len() % 16 != 0 { mac_data.push(0); }
        mac_data.extend_from_slice(ct);
        while mac_data.len() % 16 != 0 { mac_data.push(0); }
        mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
        mac_data.extend_from_slice(&(ct.len() as u64).to_le_bytes());
        if !constant_time_eq(&poly1305(&mac_data, &poly_key), tag) { return None; }
        Some(self.crypt(nonce, 1, ct))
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
    fn aead_roundtrip() {
        let c = ChaCha20Poly1305::new(&[7u8; 32]);
        let nonce = [1u8; 12];
        let mut tag = [0u8; 16];
        let ct = c.encrypt(&nonce, b"aad", b"secret message", &mut tag);
        assert_eq!(c.decrypt(&nonce, b"aad", &ct, &tag).unwrap(), b"secret message");
        tag[0] ^= 1;
        assert!(c.decrypt(&nonce, b"aad", &ct, &tag).is_none());
    }
}
