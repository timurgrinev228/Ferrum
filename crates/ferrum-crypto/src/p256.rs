//! ECDSA P-256 signature verification with in-house bigint arithmetic.

use crate::asn1::{self, DerError};
use crate::bigint::Big;
use crate::sha256::sha256;
use std::cmp::Ordering;
use std::sync::OnceLock;

fn hex(s: &str) -> Big { Big::from_bytes_be(&crate::encoding::hex_decode(s).unwrap()) }

pub fn p() -> Big { hex("FFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF") }
pub fn n() -> Big { hex("FFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551") }
fn prime() -> &'static Big { static P: OnceLock<Big> = OnceLock::new(); P.get_or_init(p) }
fn order() -> &'static Big { static N: OnceLock<Big> = OnceLock::new(); N.get_or_init(n) }
fn a() -> Big { p().sub(&Big::from_u64(3)) }
#[cfg(test)]
fn b() -> Big { hex("5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B") }
fn gx() -> Big { hex("6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296") }
fn gy() -> Big { hex("4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5") }

// Both operands are reduced, so one masked subtraction replaces a division.
// The mask comes from a constant-time comparison: scalar-dependent branches
// must never appear in field arithmetic.
fn addm(a: &Big, b: &Big, m: &Big) -> Big {
    let s = Big::add(a, b);
    let mask = 0u32.wrapping_sub(Big::ct_ge(&s, m) as u32);
    Big::ct_sub_masked(&s, m, mask)
}
fn subm(a: &Big, b: &Big, m: &Big) -> Big {
    // m - b with b < m, then addm(a, m - b, m) = (a - b) mod m.
    let mb = Big::ct_sub_masked(m, b, u32::MAX);
    addm(a, &mb, m)
}

fn shl_bits(v: &Big, s: usize) -> Big {
    if v.is_zero() || s == 0 { return v.clone(); }
    let bytes = v.to_bytes_be();
    let byte_shift = s / 8;
    let bit_shift = s % 8;
    let mut out = vec![0u8; bytes.len() + byte_shift + 1];
    for (i, &byte) in bytes.iter().enumerate() {
        out[i + 1] |= byte << bit_shift;
        if bit_shift != 0 { out[i] |= byte >> (8 - bit_shift); }
    }
    Big::from_bytes_be(&out)
}

fn shr_bits(v: &Big, s: usize) -> Big {
    let byte_shift = s / 8;
    let bit_shift = s % 8;
    let bytes = v.to_bytes_be();
    let len = (v.bit_len().saturating_sub(s) + 7) / 8;
    if len == 0 { return Big::zero(); }
    let mut out = vec![0u8; len];
    for k in 0..len {
        let idx = bytes.len() - 1 - k - byte_shift;
        out[len - 1 - k] = bytes[idx] >> bit_shift;
        if bit_shift != 0 && idx > 0 {
            out[len - 1 - k] |= (bytes[idx - 1] & ((1u16 << bit_shift) - 1) as u8) << (8 - bit_shift);
        }
    }
    Big::from_bytes_be(&out)
}

/// Fold a product modulo p using 2^256 = 2^224 - 2^192 - 2^96 + 1 (mod p).
/// Replaces a 256-step bit-by-bit division with at most eight short folds.
fn reduce_p(mut v: Big) -> Big {
    while v.bit_len() > 256 {
        let hi = shr_bits(&v, 256);
        let lo = v.sub(&shl_bits(&hi, 256));
        let folded = Big::add(&Big::add(&lo, &shl_bits(&hi, 224)), &hi);
        let folded = folded.sub(&shl_bits(&hi, 192));
        v = folded.sub(&shl_bits(&hi, 96));
    }
    if v.cmp(prime()) != Ordering::Less { v.sub(prime()) } else { v }
}

fn mulm(a: &Big, b: &Big, m: &Big) -> Big {
    // One allocation per field multiply: the scratch vector becomes the
    // product, and reduce_p folds it in place instead of cloning it.
    let mut scratch = Vec::with_capacity(16);
    a.mul_into(b, &mut scratch);
    let product = Big(scratch);
    if m.cmp(prime()) == Ordering::Equal { reduce_p(product) } else { product.div_rem2(m).1 }
}

/// Extended binary GCD: O(bits) shifts/adds instead of a Fermat exponentiation.
fn invm(a: &Big, m: &Big) -> Big {
    if a.is_zero() { return Big::zero(); }
    let one = Big::one();
    let mut u = a.div_rem2(m).1;
    let mut v = m.clone();
    let mut x = Big::one();
    let mut y = Big::zero();
    while u.cmp(&one) != Ordering::Equal && v.cmp(&one) != Ordering::Equal {
        while !u.is_zero() && !u.odd() {
            u = u.shr1();
            x = if x.odd() { Big::add(&x, m).shr1() } else { x.shr1() };
        }
        while !v.is_zero() && !v.odd() {
            v = v.shr1();
            y = if y.odd() { Big::add(&y, m).shr1() } else { y.shr1() };
        }
        if u.cmp(&v) != Ordering::Less {
            u = u.sub(&v);
            x = subm(&x, &y, m);
        } else {
            v = v.sub(&u);
            y = subm(&y, &x, m);
        }
    }
    if u.cmp(&one) == Ordering::Equal { x } else { y }
}

#[derive(Clone, Debug)]
pub struct Point { pub x: Big, pub y: Big }
impl Point {
    pub fn generator() -> Self { Self { x: gx(), y: gy() } }
    #[cfg(test)]
    fn identity() -> Self { Self { x: Big::zero(), y: Big::zero() } }
    fn is_identity(&self) -> bool { self.x.is_zero() && self.y.is_zero() }
}

/// Jacobian coordinates avoid a field inversion per point operation.
#[derive(Clone)]
struct JPoint { x: Big, y: Big, z: Big }
impl JPoint {
    fn identity() -> Self { Self { x: Big::one(), y: Big::one(), z: Big::zero() } }
    fn is_identity(&self) -> bool { self.z.is_zero() }
}

/// Cached field constants: no hex parsing or Big allocations per group operation.
struct Field<'a> {
    m: &'a Big,
    a: Big,
    two: Big,
    three: Big,
    four: Big,
    eight: Big,
}
impl<'a> Field<'a> {
    fn new(m: &'a Big) -> Self {
        Self { m, a: a(), two: Big::from_u64(2), three: Big::from_u64(3),
               four: Big::from_u64(4), eight: Big::from_u64(8) }
    }
    fn addm(&self, x: &Big, y: &Big) -> Big { addm(x, y, self.m) }
    fn subm(&self, x: &Big, y: &Big) -> Big { subm(x, y, self.m) }
    fn mulm(&self, x: &Big, y: &Big) -> Big { mulm(x, y, self.m) }

    fn double(&self, q: &JPoint) -> JPoint {
        if q.is_identity() { return q.clone(); }
        let yy = self.mulm(&q.y, &q.y);
        let s = self.mulm(&self.four, &self.mulm(&q.x, &yy));
        let zz = self.mulm(&q.z, &q.z);
        let mm = self.addm(&self.mulm(&self.three, &self.mulm(&q.x, &q.x)),
                           &self.mulm(&self.a, &self.mulm(&zz, &zz)));
        let x3 = self.subm(&self.mulm(&mm, &mm), &self.mulm(&self.two, &s));
        let y3 = self.subm(&self.mulm(&mm, &self.subm(&s, &x3)),
                           &self.mulm(&self.eight, &self.mulm(&yy, &yy)));
        let z3 = self.mulm(&self.two, &self.mulm(&q.y, &q.z));
        JPoint { x: x3, y: y3, z: z3 }
    }

    /// Jacobian + affine: z2 = 1 removes four field multiplications.
    fn add_mixed(&self, p: &JPoint, q: &Point) -> JPoint {
        if p.is_identity() { return JPoint { x: q.x.clone(), y: q.y.clone(), z: Big::one() }; }
        let z1z1 = self.mulm(&p.z, &p.z);
        let u2 = self.mulm(&q.x, &z1z1);
        let s2 = self.mulm(&q.y, &self.mulm(&p.z, &z1z1));
        let h = self.subm(&u2, &p.x);
        let r = self.subm(&s2, &p.y);
        if h.is_zero() { return if r.is_zero() { self.double(p) } else { JPoint::identity() }; }
        let hh = self.mulm(&h, &h);
        let hhh = self.mulm(&hh, &h);
        let u1hh = self.mulm(&p.x, &hh);
        let x3 = self.subm(&self.subm(&self.mulm(&r, &r), &hhh), &self.mulm(&self.two, &u1hh));
        let y3 = self.subm(&self.mulm(&r, &self.subm(&u1hh, &x3)), &self.mulm(&p.y, &hhh));
        let z3 = self.mulm(&p.z, &h);
        JPoint { x: x3, y: y3, z: z3 }
    }

    fn add(&self, p: &JPoint, q: &JPoint) -> JPoint {
        if p.is_identity() { return q.clone(); }
        if q.is_identity() { return p.clone(); }
        let z1z1 = self.mulm(&p.z, &p.z);
        let z2z2 = self.mulm(&q.z, &q.z);
        let u1 = self.mulm(&p.x, &z2z2);
        let u2 = self.mulm(&q.x, &z1z1);
        let s1 = self.mulm(&p.y, &self.mulm(&q.z, &z2z2));
        let s2 = self.mulm(&q.y, &self.mulm(&p.z, &z1z1));
        let h = self.subm(&u2, &u1);
        let r = self.subm(&s2, &s1);
        if h.is_zero() { return if r.is_zero() { self.double(p) } else { JPoint::identity() }; }
        let hh = self.mulm(&h, &h);
        let hhh = self.mulm(&hh, &h);
        let u1hh = self.mulm(&u1, &hh);
        let x3 = self.subm(&self.subm(&self.mulm(&r, &r), &hhh), &self.mulm(&self.two, &u1hh));
        let y3 = self.subm(&self.mulm(&r, &self.subm(&u1hh, &x3)), &self.mulm(&s1, &hhh));
        let z3 = self.mulm(&self.mulm(&p.z, &q.z), &h);
        JPoint { x: x3, y: y3, z: z3 }
    }

    fn affine(&self, q: &JPoint) -> Point {
        let zi = invm(&q.z, self.m);
        let zi2 = self.mulm(&zi, &zi);
        Point { x: self.mulm(&q.x, &zi2), y: self.mulm(&q.y, &self.mulm(&zi2, &zi)) }
    }
}

#[cfg(test)]
fn point_add(p1: &Point, p2: &Point, m: &Big) -> Point {
    let f = Field::new(m);
    let a = JPoint { x: p1.x.clone(), y: p1.y.clone(), z: Big::one() };
    f.affine(&f.add_mixed(&a, p2))
}

#[cfg(test)]
fn point_mul(k: &Big, point: &Point, m: &Big) -> Point {
    let f = Field::new(m);
    let mut r = JPoint::identity();
    for i in (0..k.bit_len()).rev() {
        r = f.double(&r);
        if k.bit(i) { r = f.add_mixed(&r, point); }
    }
    f.affine(&r)
}

const WINDOW: usize = 4;

fn digit(k: &Big, shift: usize) -> usize {
    let mut d = 0;
    for i in 0..WINDOW { if k.bit(shift + i) { d |= 1 << i; } }
    d
}

/// Odd multiples 1..15 of a point, built with affine additions.
fn window_table(f: &Field, point: &Point) -> Vec<JPoint> {
    let size = (1 << WINDOW) - 1;
    let base = JPoint { x: point.x.clone(), y: point.y.clone(), z: Big::one() };
    let mut table = Vec::with_capacity(size);
    table.push(base.clone());
    let mut cur = f.double(&base);
    table.push(cur.clone());
    for _ in 2..size {
        cur = f.add_mixed(&cur, point);
        table.push(cur.clone());
    }
    table
}

/// Shamir's trick with 4-bit windows: u1*G + u2*Q in one left-to-right pass.
fn shamir_mul(u1: &Big, u2: &Big, g: &Point, q: &Point, f: &Field) -> JPoint {
    let table1 = window_table(f, g);
    let table2 = window_table(f, q);
    let windows = (u1.bit_len().max(u2.bit_len()) + WINDOW - 1) / WINDOW;
    let mut acc = JPoint::identity();
    for w in (0..windows).rev() {
        for _ in 0..WINDOW { acc = f.double(&acc); }
        let d1 = digit(u1, w * WINDOW);
        if d1 != 0 { acc = f.add(&acc, &table1[d1 - 1]); }
        let d2 = digit(u2, w * WINDOW);
        if d2 != 0 { acc = f.add(&acc, &table2[d2 - 1]); }
    }
    acc
}

#[derive(Clone, Debug)]
pub struct P256PublicKey { pub point: Point }

impl P256PublicKey {
    pub fn from_spki(spki: &[u8]) -> Result<Self, DerError> {
        let t = asn1::one(spki)?;
        let parts = asn1::children(t.val)?;
        if parts.len() < 2 { return Err(DerError("EC SPKI parts")); }
        let alg = asn1::children(parts[0].val)?;
        let curve_oid = alg.get(1).and_then(|t| asn1::oid(*t).ok()).unwrap_or_default();
        if curve_oid != "1.2.840.10045.3.1.7" { return Err(DerError("unsupported curve")); }
        let bits = asn1::bit_string(parts[1])?;
        if bits.len() != 65 || bits[0] != 4 { return Err(DerError("bad EC point")); }
        Ok(Self { point: Point { x: Big::from_bytes_be(&bits[1..33]), y: Big::from_bytes_be(&bits[33..65]) } })
    }

    pub fn verify_sha256(&self, msg: &[u8], sig: &[u8]) -> bool {
        let t = match asn1::one(sig) { Ok(t) => t, Err(_) => return false };
        let nums = match asn1::children(t.val) { Ok(v) => v, Err(_) => return false };
        if nums.len() < 2 { return false; }
        let r = Big::from_bytes_be(&asn1::integer(nums[0]).unwrap_or_default());
        let s = Big::from_bytes_be(&asn1::integer(nums[1]).unwrap_or_default());
        let ord = order();
        if r.is_zero() || r.cmp(ord) != Ordering::Less
            || s.is_zero() || s.cmp(ord) != Ordering::Less { return false; }
        let z = Big::from_bytes_be(&sha256(msg));
        let w = invm(&s, ord);
        let u1 = mulm(&z, &w, ord);
        let u2 = mulm(&r, &w, ord);
        let field = Field::new(prime());
        let pt = field.affine(&shamir_mul(&u1, &u2, &Point::generator(), &self.point, &field));
        if pt.is_identity() { return false; }
        pt.x.div_rem2(ord).1.cmp(&r) == Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;

    fn pseudo(seed: u8) -> Big { Big::from_bytes_be(&sha256(&[seed])) }

    #[test]
    fn generator_on_curve() {
        let m = prime();
        let g = Point::generator();
        let f = Field::new(m);
        let lhs = f.mulm(&g.y, &g.y);
        let rhs = f.addm(&f.addm(&f.mulm(&f.mulm(&g.x, &g.x), &g.x),
                                 &f.mulm(&f.a, &g.x)), &b());
        assert_eq!(lhs, rhs);
        let twice = point_mul(&Big::from_u64(2), &g, m);
        assert_ne!(twice.x, g.x);
    }

    #[test]
    fn fast_field_ops_match_division() {
        let m = prime();
        for seed in 0..12u8 {
            let a = pseudo(seed).div_rem2(m).1;
            let b = pseudo(seed + 100).div_rem2(m).1;
            assert_eq!(addm(&a, &b, m), Big::add(&a, &b).div_rem2(m).1);
            let expected_sub = if a.cmp(&b) == Ordering::Less {
                Big::add(&a, m).sub(&b)
            } else { a.sub(&b) };
            assert_eq!(subm(&a, &b, m), expected_sub.div_rem2(m).1);
            assert_eq!(mulm(&a, &b, m), a.mul(&b).div_rem2(m).1);
        }
    }

    #[test]
    fn shamir_matches_sequential() {
        let m = prime();
        let g = Point::generator();
        let q = point_mul(&Big::from_u64(7), &g, m);
        let pairs: [(Big, Big); 4] = [
            (Big::from_u64(2), Big::from_u64(3)),
            (Big::from_u64(5), Big::from_u64(19)),
            (pseudo(7), pseudo(8)),
            (pseudo(9), Big::from_u64(1)),
        ];
        for (u, v) in pairs {
            let expected = point_add(&point_mul(&u, &g, m), &point_mul(&v, &q, m), m);
            let f = Field::new(m);
            let got = f.affine(&shamir_mul(&u, &v, &g, &q, &f));
            assert_eq!((got.x, got.y), (expected.x, expected.y));
        }
        let f = Field::new(m);
        assert!(shamir_mul(&Big::zero(), &Big::zero(), &g, &q, &f).is_identity());
    }

    #[test]
    fn ecdsa_verify_vector() {
        let cert = hex_decode(include_str!("../tests/data/cert.hex").trim()).unwrap();
        let spki = crate::spki_from_certificate(&cert).unwrap();
        let key = P256PublicKey::from_spki(&spki).unwrap();
        let sig = hex_decode("3045022100e23dd816a53d3e101109df7fc70d2cd82407c1683e9ca0d699916dd3612891d7022068daa42a2ed42caffbe387cbcb5aab49533df8d95b54e9fd0b65994d517b0fb9").unwrap();
        let transcript_hash = hex_decode("3f1f4fa4b464139b3db3c3db2d2be6e8956e136f1413b7ca495d0329500c691e").unwrap();
        let mut msg = vec![0x20u8; 64];
        msg.extend_from_slice(b"TLS 1.3, server CertificateVerify");
        msg.push(0);
        msg.extend_from_slice(&transcript_hash);
        assert!(key.verify_sha256(&msg, &sig));
        let mut bad_sig = sig.clone();
        bad_sig[60] ^= 1;
        assert!(!key.verify_sha256(&msg, &bad_sig));
        assert!(!key.verify_sha256(b"ferrum p256 verification vector", &sig));
        assert!(Point::identity().is_identity());
    }
}
