//! AES-GCM AEAD (NIST SP 800-38D) built on the in-house AES.

use crate::aes::Aes;
use crate::kdf::constant_time_eq;

/// Reduction constant for the GCM bit-reflected field: x^128 + x^7 + x^2 + x + 1.
const REDUCTION: u128 = 0xe1000_0000_0000_0000_0000_0000_0000_000;

/// Multiply by x (one shift in the reflected representation).
#[inline]
fn xtime(v: u128) -> u128 {
    (v >> 1) ^ if v & 1 != 0 { REDUCTION } else { 0 }
}

#[inline]
fn xtime8(mut v: u128) -> u128 {
    v = xtime(v);
    v = xtime(v);
    v = xtime(v);
    v = xtime(v);
    v = xtime(v);
    v = xtime(v);
    v = xtime(v);
    xtime(v)
}

/// GHASH with an 8-bit table: 16 table lookups per 16-byte block.
#[derive(Clone)]
struct Ghash {
    table: [u128; 256],
}

impl Ghash {
    fn new(h: &[u8; 16]) -> Self {
        let h = u128::from_be_bytes(*h);
        // d[p] = H * x^p. An extracted byte's bit p carries x^(7-p).
        let mut d = [0u128; 8];
        d[0] = h;
        for p in 1..8 { d[p] = xtime(d[p - 1]); }
        let mut table = [0u128; 256];
        for n in 1..256 {
            let mut v = 0u128;
            for p in 0..8 {
                if n & (1 << p) != 0 { v ^= d[7 - p]; }
            }
            table[n] = v;
        }
        Self { table }
    }

    #[inline]
    fn mul(&self, x: u128) -> u128 {
        let mut z = 0u128;
        // Process bytes from least to most significant; each step advances x^8.
        for i in 0..16 {
            z = xtime8(z);
            z ^= self.table[((x >> (8 * i)) & 0xff) as usize];
        }
        z
    }

    fn hash(&self, aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut y = 0u128;
        for block in aad.chunks(16).chain(ct.chunks(16)) {
            let b = if block.len() == 16 {
                u128::from_be_bytes(block.try_into().unwrap())
            } else {
                let mut padded = [0u8; 16];
                padded[..block.len()].copy_from_slice(block);
                u128::from_be_bytes(padded)
            };
            y = self.mul(y ^ b);
        }
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lens[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
        self.mul(y ^ u128::from_be_bytes(lens)).to_be_bytes()
    }
}

#[derive(Clone)]
pub struct AesGcm {
    cipher: Aes,
    ghash: Ghash,
}

impl AesGcm {
    pub fn new(key: &[u8]) -> Result<Self, &'static str> {
        let cipher = Aes::new(key)?;
        let h = cipher.encrypt(&[0u8; 16]);
        Ok(Self { cipher, ghash: Ghash::new(&h) })
    }

    pub fn encrypt(&self, nonce: &[u8], aad: &[u8], plaintext: &[u8], tag_out: &mut [u8; 16]) -> Vec<u8> {
        assert_eq!(nonce.len(), 12);
        let j0 = initial_counter(nonce);
        let ct = self.crypt(&j0, plaintext);
        let mut tag = self.ghash.hash(aad, &ct);
        let mask = self.cipher.encrypt(&j0);
        for i in 0..16 { tag[i] ^= mask[i]; }
        tag_out.copy_from_slice(&tag);
        ct
    }

    pub fn decrypt(&self, nonce: &[u8], aad: &[u8], ciphertext: &[u8], tag: &[u8; 16]) -> Option<Vec<u8>> {
        assert_eq!(nonce.len(), 12);
        let j0 = initial_counter(nonce);
        let mut expected = self.ghash.hash(aad, ciphertext);
        let mask = self.cipher.encrypt(&j0);
        for i in 0..16 { expected[i] ^= mask[i]; }
        if !constant_time_eq(&expected, tag) { return None; }
        Some(self.crypt(&j0, ciphertext))
    }

    /// In-place XOR of the input with the GCM keystream; one allocation total.
    fn crypt(&self, j0: &[u8; 16], input: &[u8]) -> Vec<u8> {
        let mut out = input.to_vec();
        let mut ctr = *j0;
        for chunk in out.chunks_mut(16) {
            inc32(&mut ctr);
            let ks = self.cipher.encrypt(&ctr);
            for (b, k) in chunk.iter_mut().zip(ks.iter()) { *b ^= k; }
        }
        out
    }
}

fn initial_counter(nonce: &[u8]) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..12].copy_from_slice(nonce);
    b[15] = 1;
    b
}

fn inc32(b: &mut [u8; 16]) {
    for i in (12..16).rev() {
        b[i] = b[i].wrapping_add(1);
        if b[i] != 0 { break; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::sha256::hex;

    /// Slow, direct bit-reflected multiplication used to validate the table path.
    fn gmul_ref(x: &[u8; 16], y: &[u8; 16]) -> [u8; 16] {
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

    fn ghash_ref(h: &[u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut y = [0u8; 16];
        for data in [aad, ct] {
            for block in data.chunks(16) {
                let mut b = [0u8; 16];
                b[..block.len()].copy_from_slice(block);
                for i in 0..16 { y[i] ^= b[i]; }
                y = gmul_ref(&y, h);
            }
        }
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lens[8..].copy_from_slice(&((ct.len() as u64) * 8).to_be_bytes());
        for i in 0..16 { y[i] ^= lens[i]; }
        gmul_ref(&y, h)
    }

    #[test]
    fn ghash_table_matches_bitwise() {
        let hs = [
            [0u8; 16],
            std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11)),
            [0xff; 16],
            *b"0123456789abcdef",
        ];
        for h in hs {
            let g = Ghash::new(&h);
            for len in [0, 1, 5, 15, 16, 17, 31, 32, 33, 64, 100] {
                let aad: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(3).wrapping_add(1)).collect();
                let ct: Vec<u8> = (0..len).map(|i| (i as u8).rotate_left(3) ^ 0x5a).collect();
                assert_eq!(g.hash(&aad, &ct), ghash_ref(&h, &aad, &ct), "len {len}");
            }
        }
    }

    #[test]
    fn ghash_nist_case2() {
        // NIST GCM test case 2: H and the J0 mask are fixed values for a zero key.
        let h = hex_decode("66e94bd4ef8a2c3b884cfa59ca342b2e").unwrap();
        let mask = hex_decode("58e2fccefa7e3061367f1d57a4e7455a").unwrap();
        let ct = hex_decode("0388dace60b6a392f328c2b971b2fe78").unwrap();
        let mut tag = Ghash::new(&h.try_into().unwrap()).hash(&[], &ct);
        for i in 0..16 { tag[i] ^= mask[i]; }
        assert_eq!(hex(&tag), "ab6e47d42cec13bdf53a67b21257bddf");
    }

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

    #[test]
    fn multi_block_roundtrip() {
        let g = AesGcm::new(&[0x2b; 16]).unwrap();
        let nonce: [u8; 12] = std::array::from_fn(|i| i as u8);
        let aad = vec![0x5a; 37];
        let pt: Vec<u8> = (0..4097).map(|i| (i as u8).rotate_left(1)).collect();
        let mut tag = [0u8; 16];
        let ct = g.encrypt(&nonce, &aad, &pt, &mut tag);
        assert_eq!(ct.len(), pt.len());
        assert_ne!(ct, pt);
        assert_eq!(g.decrypt(&nonce, &aad, &ct, &tag).unwrap(), pt);
        let mut bad = tag;
        bad[15] ^= 0x80;
        assert!(g.decrypt(&nonce, &aad, &ct, &bad).is_none());
    }
}
