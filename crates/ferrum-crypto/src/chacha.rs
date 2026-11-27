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
    let r0 = (load32(&key[0..4]) & 0x3ff_ffff) as u64;
    let r1 = ((load32(&key[3..7]) >> 2) & 0x3ff_ff03) as u64;
    let r2 = ((load32(&key[6..10]) >> 4) & 0x3ff_c0ff) as u64;
    let r3 = ((load32(&key[9..13]) >> 6) & 0x3f0_3fff) as u64;
    let r4 = ((load32(&key[12..16]) >> 8) & 0x00f_ffff) as u64;
    let r1_5 = r1 * 5; let r2_5 = r2 * 5; let r3_5 = r3 * 5; let r4_5 = r4 * 5;
    let s1 = load32(&key[16..20]) as u64;
    let s2 = load32(&key[20..24]) as u64;
    let s3 = load32(&key[24..28]) as u64;
    let s4 = load32(&key[28..32]) as u64;
    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut pos = 0;
    while pos < msg.len() {
        let n = (msg.len() - pos).min(16);
        let full = n == 16;
        let mut b = [0u8; 17];
        b[..n].copy_from_slice(&msg[pos..pos + n]);
        b[n] = 1;
        h0 += (load32(&b[0..4]) & 0x3ff_ffff) as u64;
        h1 += ((load32(&b[3..7]) >> 2) & 0x3ff_ffff) as u64;
        h2 += ((load32(&b[6..10]) >> 4) & 0x3ff_ffff) as u64;
        h3 += ((load32(&b[9..13]) >> 6) & 0x3ff_ffff) as u64;
        h4 += (load32(&b[12..16]) >> 8) as u64 | if full { 1 << 24 } else { 0 };
        let d0 = h0*r0  + h1*r4_5 + h2*r3_5 + h3*r2_5 + h4*r1_5;
        let d1 = h0*r1  + h1*r0   + h2*r4_5 + h3*r3_5 + h4*r2_5;
        let d2 = h0*r2  + h1*r1   + h2*r0   + h3*r4_5 + h4*r3_5;
        let d3 = h0*r3  + h1*r2   + h2*r1   + h3*r0   + h4*r4_5;
        let d4 = h0*r4  + h1*r3   + h2*r2   + h3*r1   + h4*r0;
        let mut c = d0 >> 26; h0 = d0 & 0x3ff_ffff;
        let d1 = d1 + c; c = d1 >> 26; h1 = d1 & 0x3ff_ffff;
        let d2 = d2 + c; c = d2 >> 26; h2 = d2 & 0x3ff_ffff;
        let d3 = d3 + c; c = d3 >> 26; h3 = d3 & 0x3ff_ffff;
        let d4 = d4 + c; c = d4 >> 26; h4 = d4 & 0x3ff_ffff;
        h0 += c * 5;
        c = h0 >> 26; h0 &= 0x3ff_ffff; h1 += c;
        c = h1 >> 26; h1 &= 0x3ff_ffff; h2 += c;
        c = h2 >> 26; h2 &= 0x3ff_ffff; h3 += c;
        c = h3 >> 26; h3 &= 0x3ff_ffff; h4 += c;
        c = h4 >> 26; h4 &= 0x3ff_ffff; h0 += c * 5;
        c = h0 >> 26; h0 &= 0x3ff_ffff; h1 += c;
        pos += n;
    }
    let mut c = h1 >> 26; h1 &= 0x3ff_ffff; h2 += c;
    c = h2 >> 26; h2 &= 0x3ff_ffff; h3 += c;
    c = h3 >> 26; h3 &= 0x3ff_ffff; h4 += c;
    c = h4 >> 26; h4 &= 0x3ff_ffff; h0 += c * 5;
    c = h0 >> 26; h0 &= 0x3ff_ffff; h1 += c;
    // Tag = (acc + s) mod 2^128 (not mod p).
    let mut value = h0 as u128
        | ((h1 as u128) << 26)
        | ((h2 as u128) << 52)
        | ((h3 as u128) << 78)
        | ((h4 as u128) << 104);
    let sn = u128::from_le_bytes(key[16..32].try_into().unwrap());
    value = value.wrapping_add(sn);
    value.to_le_bytes()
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
    fn rfc8439_poly1305() {
        let key = hex_decode("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b").unwrap();
        let mut k = [0u8; 32]; k.copy_from_slice(&key);
        let tag = poly1305(b"Cryptographic Forum Research Group", &k);
        assert_eq!(hex(&tag), "a8061dc1305136c6c22b8baf0c0127a9");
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
}
