//! RSA signature verification (PKCS#1 v1.5 and PSS) with in-house bigint + SHA-256.
//!
//! Modular exponentiation runs in the Montgomery domain with a sliding window,
//! so the exponentiation loop performs no heap allocation. When CRT parameters
//! are present, verification uses the two half-size exponentiations instead.

use crate::asn1::{self, DerError};
use crate::bigint::Big;
use crate::kdf::constant_time_eq;
use crate::sha256::{Sha256, sha256};
use std::cmp::Ordering;

const PUB_WINDOW: usize = 2;
#[allow(dead_code)] // CRT windowed exponentiation (planned)
const CRT_WINDOW: usize = 4;

#[derive(Clone, Debug)]
pub struct RsaPrivateCrt {
    pub p: Big,
    pub q: Big,
    pub dp: Big,
    pub dq: Big,
    /// q^-1 mod p, as in PKCS#1.
    pub qinv: Big,
}

impl RsaPrivateCrt {
    pub fn new(p: Big, q: Big, dp: Big, dq: Big, qinv: Big) -> Self {
        Self { p, q, dp, dq, qinv }
    }

    pub fn from_private(p: Big, q: Big, d: Big) -> Self {
        let dp = d.div_rem2(&p.sub(&Big::one())).1;
        let dq = d.div_rem2(&q.sub(&Big::one())).1;
        let qinv = q.modinv(&p).expect("q not invertible modulo p");
        Self { p, q, dp, dq, qinv }
    }

    fn combine(&self, m1: &Big, m2: &Big, n: &Big) -> Big {
        // m = m2 + q * ((m1 - m2) * q^-1 mod p)
        let diff = if m1.cmp(m2) == Ordering::Less {
            m1.add(&self.p).sub(m2)
        } else {
            m1.sub(m2)
        };
        let h = diff.mul(&self.qinv).div_rem2(&self.p).1;
        let out = m2.add(&self.q.mul(&h));
        debug_assert!(out.cmp(n) != Ordering::Greater);
        out
    }

    /// s^e mod n via the two CRT halves. Verification uses the public exponent,
    /// reduced modulo p-1 and q-1 (Fermat), not the private dP/dQ.
    fn modpow_public(&self, s: &Big, e: &Big, n: &Big) -> Big {
        let one = Big::one();
        let ep = e.div_rem2(&self.p.sub(&one)).1;
        let eq = e.div_rem2(&self.q.sub(&one)).1;
        let mut mp = Montgomery::new(&self.p);
        let m1 = mp.pow(s, &ep, PUB_WINDOW);
        let mut mq = Montgomery::new(&self.q);
        let m2 = mq.pow(s, &eq, PUB_WINDOW);
        self.combine(&m1, &m2, n)
    }

    /// Private exponentiation s^d mod n, used by the CRT consistency test.
    #[allow(dead_code)] // CRT windowed exponentiation (planned)
    fn modpow_private(&self, s: &Big, n: &Big) -> Big {
        let mut mp = Montgomery::new(&self.p);
        let m1 = mp.pow(s, &self.dp, CRT_WINDOW);
        let mut mq = Montgomery::new(&self.q);
        let m2 = mq.pow(s, &self.dq, CRT_WINDOW);
        self.combine(&m1, &m2, n)
    }
}

#[derive(Clone, Debug)]
pub struct RsaPublicKey {
    pub n: Big,
    pub e: Big,
    pub bits: usize,
    pub crt: Option<RsaPrivateCrt>,
}

impl RsaPublicKey {
    pub fn from_spki(spki: &[u8]) -> Result<Self, DerError> {
        let spki = asn1::one(spki)?;
        if spki.tag != 0x30 { return Err(DerError("SPKI not SEQUENCE")); }
        let parts = asn1::children(spki.val)?;
        if parts.len() < 2 { return Err(DerError("SPKI parts")); }
        let alg = asn1::children(parts[0].val)?;
        let alg_oid = asn1::oid(alg.first().copied().ok_or(DerError("algorithm OID"))?)?;
        if alg_oid != "1.2.840.113549.1.1.1" && alg_oid != "1.2.840.113549.1.1.10" {
            return Err(DerError("not RSA"));
        }
        let key_bits = asn1::bit_string(parts[1])?;
        let pk = asn1::one(key_bits)?;
        let nums = asn1::children(pk.val)?;
        if nums.len() < 2 { return Err(DerError("RSA key parts")); }
        let n = Big::from_bytes_be(&asn1::integer(nums[0])?);
        let e = Big::from_bytes_be(&asn1::integer(nums[1])?);
        let bits = n.bit_len();
        Ok(Self { n, e, bits, crt: None })
    }

    /// Attach CRT parameters to enable the two-exponentiation verify path.
    pub fn with_crt(mut self, crt: RsaPrivateCrt) -> Self {
        self.crt = Some(crt);
        self
    }

    fn em(&self, sig: &[u8]) -> Vec<u8> {
        if sig.len() != (self.bits + 7) / 8 { return Vec::new(); }
        let s = Big::from_bytes_be(sig);
        let m = match &self.crt {
            Some(crt) => crt.modpow_public(&s, &self.e, &self.n),
            None => Montgomery::new(&self.n).pow(&s, &self.e, PUB_WINDOW),
        };
        m.to_bytes_be_pad(sig.len())
    }

    pub fn verify_pkcs1v15_sha256(&self, msg: &[u8], sig: &[u8]) -> bool {
        let em = self.em(sig);
        if em.len() < 11 || em[0] != 0 || em[1] != 1 { return false; }
        let sep = em[2..].iter().position(|&b| b == 0).map(|i| i + 2).unwrap_or(0);
        if sep < 10 || em[2..sep].iter().any(|&b| b != 0xff) { return false; }
        let digest_info = sha256_digest_info(&sha256(msg));
        constant_time_eq(&em[sep + 1..], &digest_info)
    }

    pub fn verify_pss_sha256(&self, msg: &[u8], sig: &[u8], salt_len: usize) -> bool {
        let em = self.em(sig);
        let hlen = 32;
        if em.len() < hlen + 2 { return false; }
        if *em.last().unwrap() != 0xbc { return false; }
        let (masked_db, h) = em.split_at(em.len() - 1 - hlen);
        let mut db = masked_db.to_vec();
        // Streaming MGF1: XOR each block straight into DB, no mask allocation.
        for (i, block) in db.chunks_mut(hlen).enumerate() {
            let mut x = Sha256::new();
            x.update(&h[..hlen]);
            x.update(&(i as u32).to_be_bytes());
            let mask = x.finish();
            for (b, m) in block.iter_mut().zip(mask.iter()) { *b ^= m; }
        }
        // EMSA-PSS-VERIFY: clear the unused top bits of DB (8*emLen - emBits).
        let em_bits = self.bits.saturating_sub(1);
        let excess = em.len() * 8 - em_bits;
        if excess > 0 && !db.is_empty() { db[0] &= 0xffu8 >> excess.min(8); }
        // DB = PS || 0x01 || salt (the hash H is separate, not part of DB).
        let Some(n) = db.len().checked_sub(salt_len + 1) else { return false; };
        if db[..n].iter().any(|&b| b != 0) || db[n] != 1 { return false; }
        let salt = &db[n + 1..n + 1 + salt_len];
        let mut m = vec![0u8; 8];
        m.extend_from_slice(&sha256(msg));
        m.extend_from_slice(salt);
        constant_time_eq(&sha256(&m)[..], &h[..hlen])
    }
}

pub fn sha256_digest_info(digest: &[u8]) -> Vec<u8> {
    // DigestInfo ::= SEQUENCE { AlgorithmIdentifier(SHA-256, NULL), OCTET STRING }
    let prefix = [
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    let mut out = prefix.to_vec();
    out.extend_from_slice(digest);
    out
}

pub fn mgf1(seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut counter = 0u32;
    while out.len() < len {
        let mut h = Sha256::new();
        h.update(seed);
        h.update(&counter.to_be_bytes());
        out.extend_from_slice(&h.finish());
        counter += 1;
    }
    out.truncate(len);
    out
}

// --- Montgomery arithmetic over radix 2^32 limbs (little-endian) ---

type Limbs = Vec<u32>;

fn big_to_limbs(v: &Big, k: usize) -> Limbs {
    let bytes = v.to_bytes_be_pad(k * 4);
    let mut out = vec![0u32; k];
    for i in 0..k {
        let mut x = 0u32;
        let start = k * 4 - (i + 1) * 4;
        for j in 0..4 { x = (x << 8) | bytes[start + j] as u32; }
        out[i] = x;
    }
    out
}

fn limbs_to_big(v: &[u32]) -> Big {
    let mut bytes = Vec::with_capacity(v.len() * 4);
    for &x in v.iter().rev() { bytes.extend_from_slice(&x.to_be_bytes()); }
    Big::from_bytes_be(&bytes)
}

fn cmp_limbs(a: &[u32], b: &[u32]) -> Ordering {
    for i in (0..a.len()).rev() {
        match a[i].cmp(&b[i]) { Ordering::Equal => {}, o => return o }
    }
    Ordering::Equal
}

fn sub_limbs(a: &mut [u32], b: &[u32]) {
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let v = a[i] as i64 - b[i] as i64 - borrow;
        a[i] = v as u32;
        borrow = if v < 0 { 1 } else { 0 };
    }
    // A borrow of 1 means the caller is subtracting a high limb (R) as well.
    debug_assert!(borrow == 0 || borrow == 1);
}

/// -m^-1 mod 2^32 via Newton iteration; m must be odd.
fn neg_mod_inv(m: &[u32]) -> u32 {
    let mut inv = 1u32;
    for _ in 0..5 { inv = inv.wrapping_mul(2u32.wrapping_sub(m[0].wrapping_mul(inv))); }
    inv.wrapping_neg()
}

/// out = a*b*R^-1 mod m, R = 2^(32*k). Scratch `t` has length >= k+2.
fn mont_mul(a: &[u32], b: &[u32], m: &[u32], mp: u32, out: &mut [u32], t: &mut [u32]) {
    let k = m.len();
    debug_assert_eq!(a.len(), k);
    debug_assert_eq!(b.len(), k);
    debug_assert_eq!(out.len(), k);
    debug_assert!(t.len() >= k + 2);
    t.fill(0);
    for i in 0..k {
        let ai = a[i];
        let mut carry = 0u64;
        for j in 0..k {
            let v = t[j] as u64 + ai as u64 * b[j] as u64 + carry;
            t[j] = v as u32;
            carry = v >> 32;
        }
        let mut hi = t[k] as u64 + carry;
        t[k] = hi as u32;
        hi >>= 32;
        let mut p = k + 1;
        while hi != 0 {
            let v = t[p] as u64 + hi;
            t[p] = v as u32;
            hi = v >> 32;
            p += 1;
        }
        let mi = t[0].wrapping_mul(mp);
        carry = 0;
        for j in 0..k {
            let v = t[j] as u64 + mi as u64 * m[j] as u64 + carry;
            t[j] = v as u32;
            carry = v >> 32;
        }
        hi = t[k] as u64 + carry;
        t[k] = hi as u32;
        hi >>= 32;
        let mut p = k + 1;
        while hi != 0 {
            let v = t[p] as u64 + hi;
            t[p] = v as u32;
            hi = v >> 32;
            p += 1;
        }
        for j in 0..t.len() - 1 { t[j] = t[j + 1]; }
        t[t.len() - 1] = 0;
    }
    // t[k] carries the R multiple; subtracting m with a borrow reduces it too.
    if t[k] != 0 || cmp_limbs(&t[..k], m) != Ordering::Less {
        sub_limbs(&mut t[..k], m);
    }
    out.copy_from_slice(&t[..k]);
}

/// Longest odd digit of at most `w` bits ending at bit `pos`.
fn window_at(exp: &Big, pos: usize, w: usize) -> (usize, usize) {
    let mut len = w.min(pos + 1);
    while len > 1 && !exp.bit(pos + 1 - len) { len -= 1; }
    // Digit is the window read MSB-first, so its low bit is exp[pos-len+1] = 1.
    let mut digit = 0usize;
    for b in 0..len { if exp.bit(pos - b) { digit |= 1usize << (len - 1 - b); } }
    (digit, len)
}

struct Montgomery {
    modulus: Big,
    m: Limbs,
    mp: u32,
    k: usize,
    r2: Limbs,
    work: Limbs,
}

impl Montgomery {
    fn new(modulus: &Big) -> Self {
        debug_assert!(modulus.odd() && modulus.cmp(&Big::one()) == Ordering::Greater);
        let k = (modulus.bit_len() + 31) / 32;
        let m = big_to_limbs(modulus, k);
        let mp = neg_mod_inv(&m);
        let two = Big::from_u64(2);
        let r2 = big_to_limbs(&two.modpow(&Big::from_u64((64 * k) as u64), modulus), k);
        Self { modulus: modulus.clone(), m, mp, k, r2, work: vec![0u32; k + 3] }
    }

    fn mul(&mut self, a: &[u32], b: &[u32], out: &mut [u32]) {
        let (m, mp, work) = (&self.m, self.mp, &mut self.work);
        mont_mul(a, b, m, mp, out, work);
    }

    /// Sliding-window exponentiation. All buffers are allocated before the loop.
    fn pow(&mut self, base: &Big, exp: &Big, w: usize) -> Big {
        let base = base.div_rem2(&self.modulus).1;
        let base_l = big_to_limbs(&base, self.k);
        let r2 = self.r2.clone();
        let mut base_m = vec![0u32; self.k];
        self.mul(&base_l, &r2, &mut base_m);
        let mut base2 = vec![0u32; self.k];
        self.mul(&base_m, &base_m, &mut base2);

        let count = 1usize << (w - 1);
        let mut table: Vec<Limbs> = Vec::with_capacity(count);
        table.push(base_m.clone());
        for i in 1..count {
            let mut entry = vec![0u32; self.k];
            self.mul(&table[i - 1], &base2, &mut entry);
            table.push(entry);
        }

        let ebits = exp.bit_len();
        let mut top = None;
        for i in (0..ebits).rev() { if exp.bit(i) { top = Some(i); break; } }
        let Some(top) = top else { return Big::one(); };
        let (digit, len) = window_at(exp, top, w);
        let mut acc = table[(digit - 1) / 2].clone();
        let mut tmp = vec![0u32; self.k];
        let mut j = top as isize - len as isize;
        while j >= 0 {
            let pos = j as usize;
            if exp.bit(pos) {
                let (d, l) = window_at(exp, pos, w);
                for _ in 0..l {
                    self.mul(&acc, &acc, &mut tmp);
                    std::mem::swap(&mut acc, &mut tmp);
                }
                self.mul(&acc, &table[(d - 1) / 2], &mut tmp);
                std::mem::swap(&mut acc, &mut tmp);
                j -= l as isize;
            } else {
                self.mul(&acc, &acc, &mut tmp);
                std::mem::swap(&mut acc, &mut tmp);
                j -= 1;
            }
        }
        // acc is in the Montgomery domain; multiplying by plain 1 applies R^-1.
        let mut plain_one = vec![0u32; self.k];
        plain_one[0] = 1;
        let mut out = vec![0u32; self.k];
        self.mul(&acc, &plain_one, &mut out);
        limbs_to_big(&out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;

    const N: &str = "d976a0b719ee850f4773e96c19f54a7c01f370e1c504e63f1ed8cd5343cb4a16373473062921c8ef5ac135cc6eccafd3a28e192f7f95a0b386a824ab9e81bea47aa1192679e7af38a7ee332c4a08964bc51bd4a82e4bf19e6310900d7ef56c9c5259c1fc747acf13a424de6de24187dba17e09f71311aefca3cdc90050d55e31";
    const P: &str = "fb528f786e6f579736f7ce25261834b8050273d50df49d812ad7f9393ad64a8656e4a23430eb780cdc7844cd592a51db03591010f54cc27ffde746e72ea0a401";
    const Q: &str = "dd82be69f07cf99c7c13d94d8d74d32ba5d5002e01955b849dbc1acc578b18b2a099da2849641346fb3f0c0bef4555b8644e00266bcb7a95da960c63afedfa31";
    const DP: &str = "ba5a5e9dcb2d6e4266f4da7b7b42c99c85c26ac75920bfc56e5254af55ec5db83d282d0a0c181d9d53c12e2b21e99a668e95f4aece650b77c27a427ddb7a2c01";
    const DQ: &str = "0f9d83e6dbf9336f809fb595edfeea540d60b29e8ba607c99585092e968d4bb46bf5ec97227557968d67a865befc584aa3678c43291e330a155ab68ce07e1a41";
    const QINV: &str = "b4f50d10278bf2423b06260a20046bd8d30a87b995cc0762022975a2b284968b0e6d2c4f440056e8a697a6059255c3fb1cba55b0b1023ed8e47f8364e2218026";
    const MSG: &[u8] = b"ferrum rsa verification vector";
    const SIG_PKCS1: &str = "c2cdc67c8baf65655546e0d3cd1be13a0de678b80122b49f449ca187b8442685183e125f4936acc7fdeb5f7a2d4fb563134a6bff33279756ef37ce46d99319d3c7175116466bdcabf06ac212f6a475f65da3ee6516705ca03ba6ca73733d23ba4e35ead436d2f45e4473c5a4fcef6f1d910db163609a16a36cabdbab1a7bcc29";
    const SIG_PSS: &str = "497035b320227af7b61dc3535c83dfe3ab24cafd772e8321e6ff63c5673e961946037d53dcc963714f57b52964ca67c035de5d377892323ad25b07b0e42b839c113cd56f971a682ecfa4b8f8e809cc57ee54dad7a8846dbed486cac65649d699aa7ccdcb33120c43a1e3759283d0b45b3cfbfa93d17e0471201c34e6cc36701b";

    fn big(hex: &str) -> Big { Big::from_bytes_be(&hex_decode(hex).unwrap()) }

    fn key(with_crt: bool) -> RsaPublicKey {
        let n = big(N);
        let bits = n.bit_len();
        let mut k = RsaPublicKey { n, e: Big::from_u64(65537), bits, crt: None };
        if with_crt {
            k = k.with_crt(RsaPrivateCrt::new(big(P), big(Q), big(DP), big(DQ), big(QINV)));
        }
        k
    }

    #[test]
    fn pss_helper() {
        assert_eq!(mgf1(b"seed", 32), mgf1(b"seed", 32));
        assert_eq!(mgf1(b"seed", 32).len(), 32);
        assert_ne!(mgf1(b"seed", 32), mgf1(b"seed2", 32));
        let _ = hex_decode("00");
    }

    #[test]
    fn montgomery_window_matches_bigint() {
        let n = big(N);
        let base = Big::from_u64(1234567890123456789);
        let exp = Big::from_u64(65537);
        let expected = base.modpow(&exp, &n);
        assert_eq!(Montgomery::new(&n).pow(&base, &exp, PUB_WINDOW), expected);
        assert_eq!(Montgomery::new(&n).pow(&base, &exp, CRT_WINDOW), expected);
        let big_exp = big(DP);
        let expected_big = base.modpow(&big_exp, &big(P));
        assert_eq!(Montgomery::new(&big(P)).pow(&base, &big_exp, CRT_WINDOW), expected_big);
    }

    #[test]
    fn crt_matches_plain_modpow() {
        let k = key(true);
        let crt = k.crt.as_ref().unwrap();
        let sig = big(SIG_PKCS1);
        let d = big("45394c03bd4f7e2fd4f102f714744ed796cf65b998bbec875f4c685fff0eb170ccf5f73f98cc56684b1d8200a7aca4b3dbe51c0350bbd2c213356726f2781eb52a87f316a4f82b7fac6c8949f4ab3433d358bce3131d700333fa38895537f29d1c08fceae5f9ebc11c542b63886b94d7a901d3d2bfd6c5f94ff336e521918001");
        assert_eq!(crt.modpow_private(&sig, &k.n), sig.modpow(&d, &k.n));
    }

    #[test]
    fn pkcs1_verify_public_and_crt() {
        let sig = hex_decode(SIG_PKCS1).unwrap();
        for with_crt in [false, true] {
            let k = key(with_crt);
            assert!(k.verify_pkcs1v15_sha256(MSG, &sig));
            assert!(!k.verify_pkcs1v15_sha256(b"tampered", &sig));
            let mut bad = sig.clone();
            bad[0] ^= 1;
            assert!(!k.verify_pkcs1v15_sha256(MSG, &bad));
        }
    }

    #[test]
    fn pss_verify_public_and_crt() {
        let sig = hex_decode(SIG_PSS).unwrap();
        for with_crt in [false, true] {
            let k = key(with_crt);
            assert!(k.verify_pss_sha256(MSG, &sig, 32));
            assert!(!k.verify_pss_sha256(b"tampered", &sig, 32));
            let mut bad = sig.clone();
            bad[10] ^= 1;
            assert!(!k.verify_pss_sha256(MSG, &bad, 32));
        }
    }
}
