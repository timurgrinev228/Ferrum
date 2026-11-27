//! Minimal arbitrary-precision unsigned integer, radix 2^32.

use std::cmp::Ordering;
use std::ops::{Add, Mul, Sub};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Big(pub(crate) Vec<u32>);

impl Big {
    pub fn zero() -> Self { Self(Vec::new()) }
    pub fn one() -> Self { Self(vec![1]) }
    pub fn from_u64(v: u64) -> Self {
        if v == 0 { Self::zero() } else { Self(vec![v as u32, (v >> 32) as u32]).norm() }
    }
    pub fn from_bytes_be(b: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity((b.len() + 3) / 4);
        for chunk in b.rchunks(4) {
            let mut v = 0u32;
            for &x in chunk { v = (v << 8) | x as u32; }
            limbs.push(v);
        }
        Self(limbs).norm()
    }
    pub fn to_bytes_be(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.0.len() * 4);
        for &v in self.0.iter().rev() { out.extend_from_slice(&v.to_be_bytes()); }
        while out.first() == Some(&0) && out.len() > 1 { out.remove(0); }
        out
    }
    pub fn to_bytes_be_pad(&self, len: usize) -> Vec<u8> {
        let b = self.to_bytes_be();
        if b.len() >= len { b[b.len()-len..].to_vec() }
        else {
            let mut out = vec![0; len - b.len()];
            out.extend_from_slice(&b);
            out
        }
    }
    pub fn is_zero(&self) -> bool { self.0.is_empty() }
    pub fn bit_len(&self) -> usize {
        match self.0.last() {
            None => 0,
            Some(&v) => (self.0.len() - 1) * 32 + (32 - v.leading_zeros() as usize),
        }
    }
    pub fn bit(&self, i: usize) -> bool {
        let limb = i / 32;
        limb < self.0.len() && (self.0[limb] >> (i % 32)) & 1 != 0
    }
    fn norm(mut self) -> Self {
        while self.0.last() == Some(&0) { self.0.pop(); }
        self
    }
    pub fn shl1(&self) -> Self {
        let mut out = vec![0u32; self.0.len() + 1];
        let mut carry = 0u32;
        for (i, &v) in self.0.iter().enumerate() {
            out[i] = (v << 1) | carry;
            carry = v >> 31;
        }
        out[self.0.len()] = carry;
        Self(out).norm()
    }
    pub fn shr1(&self) -> Self {
        let mut out = vec![0u32; self.0.len()];
        let mut carry = 0u32;
        for i in (0..self.0.len()).rev() {
            out[i] = (self.0[i] >> 1) | (carry << 31);
            carry = self.0[i] & 1;
        }
        Self(out).norm()
    }
    pub fn cmp(&self, other: &Self) -> Ordering {
        match self.0.len().cmp(&other.0.len()) {
            Ordering::Equal => {
                for i in (0..self.0.len()).rev() {
                    match self.0[i].cmp(&other.0[i]) {
                        Ordering::Equal => {}
                        o => return o,
                    }
                }
                Ordering::Equal
            }
            o => o,
        }
    }
    pub fn add(&self, other: &Self) -> Self {
        let n = self.0.len().max(other.0.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry = 0u64;
        for i in 0..n {
            let v = self.0.get(i).copied().unwrap_or(0) as u64
                + other.0.get(i).copied().unwrap_or(0) as u64 + carry;
            out.push(v as u32);
            carry = v >> 32;
        }
        if carry != 0 { out.push(carry as u32); }
        Self(out).norm()
    }
    /// self - other; panics if other > self.
    pub fn sub(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.0.len());
        let mut borrow = 0i64;
        for i in 0..self.0.len() {
            let v = self.0[i] as i64 - other.0.get(i).copied().unwrap_or(0) as i64 - borrow;
            out.push(v as u32);
            borrow = if v < 0 { 1 } else { 0 };
        }
        debug_assert_eq!(borrow, 0, "bigint subtraction underflow");
        Self(out).norm()
    }
    /// Schoolbook multiply into caller-owned storage. Reusing the vector
    /// avoids a fresh heap allocation for every field multiplication in ECDSA.
    pub(crate) fn mul_into(&self, other: &Self, out: &mut Vec<u32>) {
        out.clear();
        if self.is_zero() || other.is_zero() { return; }
        out.resize(self.0.len() + other.0.len(), 0);
        for (i, &a) in self.0.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.0.iter().enumerate() {
                let v = out[i + j] as u64 + a as u64 * b as u64 + carry;
                out[i + j] = v as u32;
                carry = v >> 32;
            }
            out[i + other.0.len()] = carry as u32;
        }
        while out.last() == Some(&0) { out.pop(); }
    }

    pub fn mul(&self, other: &Self) -> Self {
        let mut out = Vec::new();
        self.mul_into(other, &mut out);
        Self(out)
    }
    pub fn div_rem2(&self, other: &Self) -> (Self, Self) {
        assert!(!other.is_zero());
        if self.cmp(other) == Ordering::Less { return (Self::zero(), self.clone()); }
        let mut q = Self::zero();
        let mut r = Self::zero();
        fn set_low_bit(v: &mut Big) {
            if v.0.is_empty() { v.0.push(1); } else { v.0[0] |= 1; }
        }
        for i in (0..self.bit_len()).rev() {
            r = r.shl1();
            if self.bit(i) { set_low_bit(&mut r); }
            if r.cmp(other) != Ordering::Less {
                r = r.sub(other);
                q = q.shl1();
                set_low_bit(&mut q);
            } else {
                q = q.shl1();
            }
        }
        (q.norm(), r.norm())
    }
    pub fn modpow(&self, exp: &Self, modulus: &Self) -> Self {
        assert!(!modulus.is_zero(), "modulus must be non-zero");
        if !modulus.odd() { return modpow_binary(self, exp, modulus); }
        montgomery_modpow(self, exp, modulus)
    }
    /// Modular inverse via Fermat (modulus is prime in our P-256 use).
    pub fn modinv(&self, modulus: &Self) -> Option<Self> {
        if self.is_zero() { return None; }
        Some(self.modpow(&modulus.sub(&Self::from_u64(2)), modulus))
    }
    pub fn odd(&self) -> bool { self.0.first().map(|v| v & 1 != 0).unwrap_or(false) }

    /// Constant-time equality over the longer of the two limb vectors.
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_limbs(&self.0, &other.0) != 0
    }

    /// Constant-time `self >= other` over the longer of the two vectors.
    pub fn ct_ge(&self, other: &Self) -> bool {
        ct_ge_limbs(&self.0, &other.0) != 0
    }

    /// `self - other`, applied only where every bit of `mask` is set.
    pub fn ct_sub_masked(&self, other: &Self, mask: u32) -> Self {
        Big(ct_sub_masked_limbs(&self.0, &other.0, mask)).norm()
    }
}

/// Branchless unsigned comparison of two u32 values: 1 when `a < b`.
#[inline(always)]
fn u32_lt(a: u32, b: u32) -> u32 {
    let diff = a.wrapping_sub(b);
    (((!a & b) | (!(a ^ b) & diff)) >> 31) & 1
}

/// Branchless unsigned equality: 1 when `a == b`.
#[inline(always)]
fn u32_eq(a: u32, b: u32) -> u32 {
    let ne = (a ^ b) | (a ^ b).wrapping_neg();
    1u32.wrapping_sub((ne >> 31) & 1)
}

fn ct_eq_limbs(a: &[u32], b: &[u32]) -> u32 {
    let n = a.len().max(b.len());
    let mut eq = 1u32;
    for i in 0..n {
        let ai = a.get(i).copied().unwrap_or(0);
        let bi = b.get(i).copied().unwrap_or(0);
        eq &= u32_eq(ai, bi);
    }
    eq
}

/// Constant-time `a >= b`, returning a 0/1 mask. Shorter inputs are zero-extended.
pub(crate) fn ct_ge_limbs(a: &[u32], b: &[u32]) -> u32 {
    let n = a.len().max(b.len());
    let mut lt = 0u32;
    let mut eq = 1u32;
    for i in (0..n).rev() {
        let ai = a.get(i).copied().unwrap_or(0);
        let bi = b.get(i).copied().unwrap_or(0);
        lt |= eq & u32_lt(ai, bi);
        eq &= u32_eq(ai, bi);
    }
    1u32.wrapping_sub(lt)
}

/// `a - b`, minus applied only where every bit of `mask` is set.
/// Runs in time independent of the values of `a` and `b`.
pub(crate) fn ct_sub_masked_limbs(a: &[u32], b: &[u32], mask: u32) -> Vec<u32> {
    let n = a.len().max(b.len());
    let mut out = vec![0u32; n];
    let mut borrow = 0u64;
    for i in 0..n {
        let ai = a.get(i).copied().unwrap_or(0) as u64;
        let bi = b.get(i).copied().unwrap_or(0) as u64;
        let v = ai.wrapping_sub(bi.wrapping_add(borrow));
        borrow = (v >> 63) & 1;
        let original = a.get(i).copied().unwrap_or(0);
        out[i] = (original & !mask) | ((v as u32) & mask);
    }
    out
}

// Reference path for even moduli (Montgomery needs an odd modulus).
fn modpow_binary(base: &Big, exp: &Big, modulus: &Big) -> Big {
    let mut b = base.div_rem2(modulus).1;
    let mut result = Big::one();
    for i in 0..exp.bit_len() {
        if exp.bit(i) { result = result.mul(&b).div_rem2(modulus).1; }
        b = b.mul(&b).div_rem2(modulus).1;
    }
    result
}

// -m[0]^{-1} mod 2^32, Newton iteration (odd input).
fn mont_inverse(m0: u32) -> u32 {
    debug_assert_eq!(m0 & 1, 1);
    let mut inv = m0;
    for _ in 0..5 { inv = inv.wrapping_mul(2u32.wrapping_sub(m0.wrapping_mul(inv))); }
    0u32.wrapping_sub(inv)
}

// out = 2*x mod m; tmp has n+1 limbs and is reused, no allocation.
fn double_mod(x: &[u32], m: &[u32], out: &mut [u32], tmp: &mut [u32]) {
    let n = m.len();
    let mut carry = 0u64;
    for i in 0..n {
        let v = ((x[i] as u64) << 1) | carry;
        tmp[i] = v as u32;
        carry = v >> 32;
    }
    tmp[n] = carry as u32;
    let ge = ct_ge_limbs(&tmp[..n], m) | (tmp[n] != 0) as u32;
    let mask = 0u32.wrapping_sub(ge);
    let reduced = ct_sub_masked_limbs(&tmp[..n], m, mask);
    out.copy_from_slice(&reduced);
    tmp[n] &= !mask;
}

// out = a*b*R^{-1} mod m. t is a reusable 2n+1 limb scratch buffer.
fn mont_mul(a: &[u32], b: &[u32], m: &[u32], mp: u32, t: &mut [u32], out: &mut [u32]) {
    let n = m.len();
    t.fill(0);
    for i in 0..n {
        let mut carry = 0u64;
        let ai = a[i] as u64;
        for j in 0..n {
            let v = t[i + j] as u64 + ai * b[j] as u64 + carry;
            t[i + j] = v as u32;
            carry = v >> 32;
        }
        t[i + n] = carry as u32;
    }
    for i in 0..n {
        let u = t[i].wrapping_mul(mp) as u64;
        let mut carry = 0u64;
        for j in 0..n {
            let v = t[i + j] as u64 + u * m[j] as u64 + carry;
            t[i + j] = v as u32;
            carry = v >> 32;
        }
        let mut k = i + n;
        while carry != 0 {
            let v = t[k] as u64 + carry;
            t[k] = v as u32;
            carry = v >> 32;
            k += 1;
        }
    }
    // Quotient is t[n..=2n]; it is < 2m, so one conditional subtraction suffices.
    let ge = ct_ge_limbs(&t[n..2 * n], m) | (t[2 * n] != 0) as u32;
    let mask = 0u32.wrapping_sub(ge);
    let reduced = ct_sub_masked_limbs(&t[n..2 * n], m, mask);
    out.copy_from_slice(&reduced);
    t[2 * n] &= !mask;
}

fn montgomery_modpow(base: &Big, exp: &Big, modulus: &Big) -> Big {
    let n = modulus.0.len();
    let m = &modulus.0;
    let mp = mont_inverse(m[0]);

    // R mod m and R^2 mod m by repeated doubling (once, outside the exponent loop).
    let mut cur = vec![0u32; n];
    let mut nxt = vec![0u32; n];
    let mut tmp = vec![0u32; n + 1];
    cur[0] = 1;
    for _ in 0..(32 * n) {
        double_mod(&cur, m, &mut nxt, &mut tmp);
        std::mem::swap(&mut cur, &mut nxt);
    }
    let r = cur.clone();
    for _ in 0..(32 * n) {
        double_mod(&cur, m, &mut nxt, &mut tmp);
        std::mem::swap(&mut cur, &mut nxt);
    }
    let r2 = cur;

    let rem = base.div_rem2(modulus).1;
    let mut b = vec![0u32; n];
    b[..rem.0.len()].copy_from_slice(&rem.0);

    let mut t = vec![0u32; 2 * n + 1];
    let mut g = vec![0u32; n];
    mont_mul(&b, &r2, m, mp, &mut t, &mut g);

    // Window table, all digit values 0..2^w-1 in Montgomery form.
    let bits = exp.bit_len();
    let w = if bits >= 512 { 5 } else { 4 };
    let table_len = 1usize << w;
    let mut table = vec![vec![0u32; n]; table_len];
    table[0].copy_from_slice(&r);
    for i in 1..table_len {
        mont_mul(&table[i - 1], &g, m, mp, &mut t, &mut nxt);
        table[i].copy_from_slice(&nxt);
    }

    let mut acc = r;
    let mut acc2 = vec![0u32; n];
    let mut remaining = bits;
    let mut first = true;
    while remaining > 0 {
        let take = if first { (remaining - 1) % w + 1 } else { w };
        let mut digit = 0usize;
        for bit in ((remaining - take)..remaining).rev() {
            digit = (digit << 1) | exp.bit(bit) as usize;
        }
        for _ in 0..take {
            mont_mul(&acc, &acc, m, mp, &mut t, &mut acc2);
            std::mem::swap(&mut acc, &mut acc2);
        }
        if digit != 0 {
            mont_mul(&acc, &table[digit], m, mp, &mut t, &mut acc2);
            std::mem::swap(&mut acc, &mut acc2);
        }
        remaining -= take;
        first = false;
    }

    let mut one = vec![0u32; n];
    one[0] = 1;
    mont_mul(&acc, &one, m, mp, &mut t, &mut acc2);
    Big(acc2).norm()
}

impl Add for &Big { type Output = Big; fn add(self, o: &Big) -> Big { Big::add(self, o) } }
impl Sub for &Big { type Output = Big; fn sub(self, o: &Big) -> Big { Big::sub(self, o) } }
impl Mul for &Big { type Output = Big; fn mul(self, o: &Big) -> Big { Big::mul(self, o) } }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    #[test]
    fn arithmetic() {
        let a = Big::from_u64(1234567890123456789);
        let b = Big::from_u64(987654321);
        assert_eq!((&a + &b).div_rem2(&b).1, a.div_rem2(&b).1);
        assert_eq!(a.mul(&b).div_rem2(&b).1, Big::zero());
        assert_eq!(a.div_rem2(&b).0.mul(&b).add(&a.div_rem2(&b).1), a);
        let p = Big::from_bytes_be(&[0xff; 32]);
        assert_eq!(Big::from_u64(3).modpow(&Big::from_u64(5), &p), Big::from_u64(243));
    }
    #[test]
    fn modinv_prime_field() {
        let m = Big::from_bytes_be(&hex_decode("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff").unwrap());
        let x = Big::from_u64(3).modinv(&m).unwrap();
        assert_eq!(Big::from_u64(3).mul(&x).div_rem2(&m).1, Big::one());
    }
    #[test]
    fn constant_time_helpers() {
        let a = Big::from_bytes_be(&[0xff, 0x01, 0x02, 0x03]);
        let b = Big::from_bytes_be(&[0xff, 0x01, 0x02, 0x04]);
        assert!(a.ct_eq(&a));
        assert!(!a.ct_eq(&b));
        assert!(b.ct_ge(&a));
        assert!(!a.ct_ge(&b));
        assert!(Big::from_u64(0).ct_eq(&Big::zero()));
        assert!(Big::from_u64(7).ct_ge(&Big::from_u64(7)));
        // Masked subtraction: applied or skipped without branching on values.
        let m = Big::from_bytes_be(&[0xff; 32]);
        let sub = Big::from_u64(3);
        let x = Big::from_bytes_be(&[0xab; 32]);
        assert_eq!(x.ct_sub_masked(&sub, u32::MAX), x.sub(&sub));
        assert_eq!(x.ct_sub_masked(&sub, 0), x);
        assert_eq!(addm_consttime(&x, &x, &m), x.add(&x).div_rem2(&m).1);
    }

    fn addm_consttime(a: &Big, b: &Big, m: &Big) -> Big {
        let s = a.add(b);
        Big::ct_sub_masked(&s, m, 0u32.wrapping_sub(Big::ct_ge(&s, m) as u32))
    }

    #[test]
    fn bytes() {
        let v = Big::from_bytes_be(&[0x01, 0x02, 0x03]);
        assert_eq!(v.to_bytes_be(), vec![1, 2, 3]);
        assert_eq!(v.to_bytes_be_pad(5), vec![0, 0, 1, 2, 3]);
    }

    #[test]
    fn montgomery_matches_binary() {
        let p = Big::from_bytes_be(&[0xff; 32]);
        let cases = [
            (Big::from_u64(3), Big::from_u64(5), p.clone()),
            (Big::from_u64(0), Big::zero(), p.clone()),
            (Big::from_u64(0), Big::from_u64(7), p.clone()),
            (Big::from_u64(7), Big::zero(), p.clone()),
            (Big::from_u64(1), Big::from_u64(12345), Big::one()),
            (Big::from_u64(9), Big::from_u64(13), Big::from_u64(10)),
            (Big::from_u64(17), Big::from_u64(19), Big::from_u64(3)),
        ];
        for (b, e, m) in cases {
            assert_eq!(b.modpow(&e, &m), modpow_binary(&b, &e, &m));
        }
    }

    #[test]
    fn montgomery_random_vectors() {
        let m = Big::from_bytes_be(&hex_decode("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff").unwrap());
        let mut state = 0x9e3779b97f4a7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for len in [1usize, 2, 4, 8, 12] {
            let mut bl = Vec::with_capacity(len);
            let mut el = Vec::with_capacity(len);
            for _ in 0..len {
                bl.push(next() as u32);
                el.push((next() as u32) | 1);
            }
            let b = Big(bl).norm();
            let e = Big(el).norm();
            assert_eq!(b.modpow(&e, &m), modpow_binary(&b, &e, &m));
        }
    }

    #[test]
    fn montgomery_windows_all_lengths() {
        let m = Big::from_u64(268435459);
        let b = Big::from_u64(123456789);
        for bits in 1..=70 {
            let mut limbs = vec![0u32; (bits + 31) / 32];
            for i in 0..bits { limbs[i / 32] |= 1 << (i % 32); }
            let e = Big(limbs);
            assert_eq!(b.modpow(&e, &m), modpow_binary(&b, &e, &m));
        }
    }
}
