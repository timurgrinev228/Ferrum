//! AES-GCM AEAD (NIST SP 800-38D) built on the in-house AES.

use crate::aes::Aes;
use crate::kdf::constant_time_eq;

#[derive(Clone)]
pub struct AesGcm { cipher: Aes }

impl AesGcm {
    pub fn new(key: &[u8]) -> Result<Self, &'static str> { Ok(Self { cipher: Aes::new(key)? }) }

    pub fn encrypt(&self, nonce: &[u8], aad: &[u8], plaintext: &[u8], tag_out: &mut [u8; 16]) -> Vec<u8> {
        assert_eq!(nonce.len(), 12);
        let h = self.cipher.encrypt(&[0u8; 16]);
        let j0 = {
            let mut b = [0u8; 16];
            b[..12].copy_from_slice(nonce);
            b[15] = 1;
            b
        };
        let mut ctr = j0;
        let mut ct = Vec::with_capacity(plaintext.len());
        for chunk in plaintext.chunks(16) {
            inc32(&mut ctr);
            let ks = self.cipher.encrypt(&ctr);
            for (i, &b) in chunk.iter().enumerate() { ct.push(b ^ ks[i]); }
        }
        let mut ghash = ghash(&h, aad, &ct);
        let mask = self.cipher.encrypt(&j0);
        for i in 0..16 { ghash[i] ^= mask[i]; }
        tag_out.copy_from_slice(&ghash);
        ct
    }

    pub fn decrypt(&self, nonce: &[u8], aad: &[u8], ciphertext: &[u8], tag: &[u8; 16]) -> Option<Vec<u8>> {
        assert_eq!(nonce.len(), 12);
        let h = self.cipher.encrypt(&[0u8; 16]);
        let j0 = {
            let mut b = [0u8; 16];
            b[..12].copy_from_slice(nonce);
            b[15] = 1;
            b
        };
        let mut expected = ghash(&h, aad, ciphertext);
        let mask = self.cipher.encrypt(&j0);
        for i in 0..16 { expected[i] ^= mask[i]; }
        if !constant_time_eq(&expected, tag) { return None; }
        let mut ctr = j0;
        let mut pt = Vec::with_capacity(ciphertext.len());
        for chunk in ciphertext.chunks(16) {
            inc32(&mut ctr);
            let ks = self.cipher.encrypt(&ctr);
            for (i, &b) in chunk.iter().enumerate() { pt.push(b ^ ks[i]); }
        }
        Some(pt)
    }
}

fn inc32(b: &mut [u8; 16]) {
    for i in (12..16).rev() {
        b[i] = b[i].wrapping_add(1);
        if b[i] != 0 { break; }
    }
}

fn ghash(h: &[u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let mut y = [0u8; 16];
    for block in aad.chunks(16) {
        let mut b = [0u8; 16];
        b[..block.len()].copy_from_slice(block);
        for i in 0..16 { y[i] ^= b[i]; }
        y = gmul(&y, h);
    }
    for block in ct.chunks(16) {
        let mut b = [0u8; 16];
        b[..block.len()].copy_from_slice(block);
        for i in 0..16 { y[i] ^= b[i]; }
        y = gmul(&y, h);
    }
    let mut lens = [0u8; 16];
    lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    lens[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
    for i in 0..16 { y[i] ^= lens[i]; }
    gmul(&y, h)
}

/// GF(2^128) multiplication in the GCM bit-reflected representation.
fn gmul(x: &[u8; 16], y: &[u8; 16]) -> [u8; 16] {
    let mut z = [0u8; 16];
    let mut v = *y;
    for i in 0..128 {
        let bit = (x[i / 8] >> (7 - i % 8)) & 1;
        if bit != 0 { for j in 0..16 { z[j] ^= v[j]; } }
        let lsb = v[15] & 1;
        for j in (1..16).rev() { v[j] = (v[j] >> 1) | ((v[j - 1] & 1) << 7); }
        v[0] >>= 1;
        if lsb != 0 { v[0] ^= 0xe1; }
    }
    z
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::sha256::hex;
    #[test]
    fn nist_vectors() {
        let g = AesGcm::new(&[0u8; 16]).unwrap();
        let nonce = [0u8; 12];
        let mut tag = [0u8; 16];
        let ct = g.encrypt(&nonce, &[], &[], &mut tag);
        assert!(ct.is_empty());
        assert_eq!(hex(&tag), "58e2fccefa7e3061367f1d57a4e7455a");

        let mut tag2 = [0u8; 16];
        let ct2 = g.encrypt(&nonce, &[], &[0u8; 16], &mut tag2);
        assert_eq!(hex(&ct2), "0388dace60b6a392f328c2b971b2fe78");
        assert_eq!(hex(&tag2), "ab6e47d42cec13bdf53a67b21257bddf");
        assert_eq!(g.decrypt(&nonce, &[], &ct2, &tag2).unwrap(), vec![0u8; 16]);
        tag2[0] ^= 1;
        assert!(g.decrypt(&nonce, &[], &ct2, &tag2).is_none());

        // Random key, non-empty AAD (TLS record header shape).
        let k: [u8; 16] = std::array::from_fn(|i| (i + 1) as u8);
        let iv: [u8; 12] = std::array::from_fn(|i| (15 - i) as u8);
        let g2 = AesGcm::new(&k).unwrap();
        let mut tag3 = [0u8; 16];
        let ct3 = g2.encrypt(&iv, &[0x17, 3, 3, 0, 21], b"hello", &mut tag3);
        assert_eq!([ct3.clone(), tag3.to_vec()].concat(), hex_decode("388458bb539d322f1d8b95c746e4f919458d2f9bf8").unwrap());
        assert!(g.decrypt(&nonce, &[], &ct2, &tag2).is_none());
    }
}
