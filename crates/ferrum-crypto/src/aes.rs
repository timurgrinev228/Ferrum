//! AES-128/192/256 block cipher (FIPS 197), written from scratch.
//!
//! Encryption and decryption use precomputed T-tables: one SubBytes +
//! ShiftRows + MixColumns round is four table lookups and four XORs per
//! column. The expanded key schedule lives inline in the struct, so creating
//! a cipher and processing a block allocate nothing.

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

const fn xtime(x: u8) -> u8 { (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 } }

/// Pack four state bytes into a column word (byte 0 in the low bits).
const fn word(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    b0 as u32 | (b1 as u32) << 8 | (b2 as u32) << 16 | (b3 as u32) << 24
}

/// TEi[x] is the contribution of SubBytes(x) in input byte position i
/// to the four output bytes of MixColumns, after ShiftRows.
const fn build_te(i: usize) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut x = 0usize;
    while x < 256 {
        let s = SBOX[x];
        let s2 = xtime(s);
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

/// TDi[x] is the same for InvSubBytes/InvMixColumns.
const fn build_td(i: usize) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut x = 0usize;
    while x < 256 {
        let s = INV[x];
        let s2 = xtime(s);
        let s4 = xtime(s2);
        let s8 = xtime(s4);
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

fn sub_word(w: u32) -> u32 {
    word(SBOX[b0(w)], SBOX[b1(w)], SBOX[b2(w)], SBOX[b3(w)])
}

/// Equivalent inverse cipher: the inner round keys are InvMixColumns'd,
/// so the same T-tables can be used for both directions.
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

#[inline(always)]
fn dec_round(s: &mut [u32; 4], rk: &[u32; 4]) {
    let (a, b, c, d) = (s[0], s[1], s[2], s[3]);
    s[0] = TD0[b0(a)] ^ TD1[b1(d)] ^ TD2[b2(c)] ^ TD3[b3(b)] ^ rk[0];
    s[1] = TD0[b0(b)] ^ TD1[b1(a)] ^ TD2[b2(d)] ^ TD3[b3(c)] ^ rk[1];
    s[2] = TD0[b0(c)] ^ TD1[b1(b)] ^ TD2[b2(a)] ^ TD3[b3(d)] ^ rk[2];
    s[3] = TD0[b0(d)] ^ TD1[b1(c)] ^ TD2[b2(b)] ^ TD3[b3(a)] ^ rk[3];
}

#[inline(always)]
fn dec_final(s: &mut [u32; 4], rk: &[u32; 4]) {
    let (a, b, c, d) = (s[0], s[1], s[2], s[3]);
    s[0] = word(INV[b0(a)], INV[b1(d)], INV[b2(c)], INV[b3(b)]) ^ rk[0];
    s[1] = word(INV[b0(b)], INV[b1(a)], INV[b2(d)], INV[b3(c)]) ^ rk[1];
    s[2] = word(INV[b0(c)], INV[b1(b)], INV[b2(a)], INV[b3(d)]) ^ rk[2];
    s[3] = word(INV[b0(d)], INV[b1(c)], INV[b2(b)], INV[b3(a)]) ^ rk[3];
}

#[inline(always)]
fn load(block: &[u8; 16]) -> [u32; 4] {
    std::array::from_fn(|i| {
        u32::from_le_bytes(block[i * 4..i * 4 + 4].try_into().unwrap())
    })
}

#[inline(always)]
fn store(s: &[u32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for i in 0..4 { out[i * 4..i * 4 + 4].copy_from_slice(&s[i].to_le_bytes()); }
    out
}

#[derive(Clone)]
pub struct Aes {
    enc_keys: [[u32; 4]; 15],
    dec_keys: [[u32; 4]; 15],
    rounds: usize,
}

impl Aes {
    pub fn new(key: &[u8]) -> Result<Self, &'static str> {
        let nk = match key.len() { 16 => 4, 24 => 6, 32 => 8, _ => return Err("bad AES key length") };
        let rounds = nk + 6;
        let total = 4 * (rounds + 1);

        let mut w = [[0u32; 4]; 15];
        for i in 0..nk {
            w[i / 4][i % 4] = u32::from_le_bytes(key[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in nk..total {
            let prev = w[(i - 1) / 4][(i - 1) % 4];
            let t = if i % nk == 0 {
                sub_word(prev.rotate_right(8)) ^ RCON[i / nk] as u32
            } else if nk > 6 && i % nk == 4 {
                sub_word(prev)
            } else {
                prev
            };
            w[i / 4][i % 4] = w[(i - nk) / 4][(i - nk) % 4] ^ t;
        }

        let mut enc_keys = [[0u32; 4]; 15];
        enc_keys[..=rounds].copy_from_slice(&w[..=rounds]);
        let mut dec_keys = [[0u32; 4]; 15];
        for r in 1..rounds {
            for c in 0..4 { dec_keys[r][c] = inv_mix_word(enc_keys[r][c]); }
        }
        Ok(Self { enc_keys, dec_keys, rounds })
    }

    pub fn encrypt(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = load(block);
        for i in 0..4 { s[i] ^= self.enc_keys[0][i]; }
        for r in 1..self.rounds { enc_round(&mut s, &self.enc_keys[r]); }
        enc_final(&mut s, &self.enc_keys[self.rounds]);
        store(&s)
    }

    pub fn decrypt(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = load(block);
        for i in 0..4 { s[i] ^= self.enc_keys[self.rounds][i]; }
        for r in (1..self.rounds).rev() { dec_round(&mut s, &self.dec_keys[r]); }
        dec_final(&mut s, &self.enc_keys[0]);
        store(&s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::sha256::hex;

    fn block(hex_str: &str) -> [u8; 16] {
        let v = hex_decode(hex_str).unwrap();
        let mut b = [0u8; 16];
        b.copy_from_slice(&v);
        b
    }

    #[test]
    fn fips197() {
        let key = hex_decode("000102030405060708090a0b0c0d0e0f").unwrap();
        let b = block("00112233445566778899aabbccddeeff");
        let aes = Aes::new(&key).unwrap();
        let ct = aes.encrypt(&b);
        assert_eq!(hex(&ct), "69c4e0d86a7b0430d8cdb78070b4c55a");
        assert_eq!(aes.decrypt(&ct), b);
        let key2: [u8; 16] = std::array::from_fn(|i| (i + 1) as u8);
        let aes2 = Aes::new(&key2).unwrap();
        assert_eq!(hex(&aes2.encrypt(&b)), "132cf6b5593efc9d46f9f6c50b420fdf");
    }

    #[test]
    fn aes192() {
        let key = hex_decode("000102030405060708090a0b0c0d0e0f1011121314151617").unwrap();
        let b = block("00112233445566778899aabbccddeeff");
        let aes = Aes::new(&key).unwrap();
        let ct = aes.encrypt(&b);
        assert_eq!(hex(&ct), "dda97ca4864cdfe06eaf70a0ec0d7191");
        assert_eq!(aes.decrypt(&ct), b);
    }

    #[test]
    fn aes256() {
        let key = hex_decode("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
        let b = block("00112233445566778899aabbccddeeff");
        let aes = Aes::new(&key).unwrap();
        let ct = aes.encrypt(&b);
        assert_eq!(hex(&ct), "8ea2b7ca516745bfeafc49904b496089");
        assert_eq!(aes.decrypt(&ct), b);
    }

    // NIST SP 800-38A, F.1.1 / F.1.2 (ECB, AES-128 and AES-256).
    #[test]
    fn sp800_38a_ecb() {
        let k128 = hex_decode("2b7e151628aed2a6abf7158809cf4f3c").unwrap();
        let a = Aes::new(&k128).unwrap();
        for (pt, ct) in [
            ("6bc1bee22e409f96e93d7e117393172a", "3ad77bb40d7a3660a89ecaf32466ef97"),
            ("ae2d8a571e03ac9c9eb76fac45af8e51", "f5d3d58503b9699de785895a96fdbaaf"),
            ("30c81c46a35ce411e5fbc1191a0a52ef", "43b1cd7f598ece23881b00e3ed030688"),
        ] {
            let b = block(pt);
            let e = a.encrypt(&b);
            assert_eq!(hex(&e), ct);
            assert_eq!(a.decrypt(&e), b);
        }

        let k256 = hex_decode("603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4").unwrap();
        let a = Aes::new(&k256).unwrap();
        for (pt, ct) in [
            ("6bc1bee22e409f96e93d7e117393172a", "f3eed1bdb5d2a03c064b5a7e3db181f8"),
            ("ae2d8a571e03ac9c9eb76fac45af8e51", "591ccb10d410ed26dc5ba74a31362870"),
        ] {
            let b = block(pt);
            let e = a.encrypt(&b);
            assert_eq!(hex(&e), ct);
            assert_eq!(a.decrypt(&e), b);
        }
    }

    #[test]
    fn roundtrip_and_invalid_keys() {
        for len in [16, 24, 32] {
            let key: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37).wrapping_add(11)).collect();
            let aes = Aes::new(&key).unwrap();
            let clone = aes.clone();
            for n in 0u8..32 {
                let b = std::array::from_fn(|i| n.wrapping_mul(17).wrapping_add((i as u8).wrapping_mul(31)));
                let e = aes.encrypt(&b);
                assert_ne!(e, b);
                assert_eq!(aes.decrypt(&e), b);
                assert_eq!(clone.encrypt(&b), e);
            }
        }
        for len in [0, 1, 15, 17, 23, 25, 31, 33] {
            assert!(Aes::new(&vec![0u8; len]).is_err());
        }
    }
}
