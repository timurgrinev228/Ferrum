//! Minimal arbitrary-precision unsigned integer, radix 2^32.

use std::cmp::Ordering;
use std::ops::{Add, Mul, Sub};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Big(Vec<u32>);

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
    pub fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() { return Self::zero(); }
        let mut out = vec![0u32; self.0.len() + other.0.len()];
        for (i, &a) in self.0.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.0.iter().enumerate() {
                let v = out[i + j] as u64 + a as u64 * b as u64 + carry;
                out[i + j] = v as u32;
                carry = v >> 32;
            }
            out[i + other.0.len()] = carry as u32;
        }
        Self(out).norm()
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
        let mut base = self.div_rem2(modulus).1;
        let mut result = Self::one();
        for i in 0..exp.bit_len() {
            if exp.bit(i) {
                result = result.mul(&base).div_rem2(modulus).1;
            }
            base = base.mul(&base).div_rem2(modulus).1;
        }
        result
    }
    /// Modular inverse via Fermat (modulus is prime in our P-256 use).
    pub fn modinv(&self, modulus: &Self) -> Option<Self> {
        if self.is_zero() { return None; }
        Some(self.modpow(&modulus.sub(&Self::from_u64(2)), modulus))
    }
    pub fn odd(&self) -> bool { self.0.first().map(|v| v & 1 != 0).unwrap_or(false) }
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
    fn bytes() {
        let v = Big::from_bytes_be(&[0x01, 0x02, 0x03]);
        assert_eq!(v.to_bytes_be(), vec![1, 2, 3]);
        assert_eq!(v.to_bytes_be_pad(5), vec![0, 0, 1, 2, 3]);
    }
}
