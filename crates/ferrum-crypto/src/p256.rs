//! ECDSA P-256 signature verification with in-house bigint arithmetic.

use crate::asn1::{self, DerError};
use crate::bigint::Big;
use crate::sha256::sha256;

fn hex(s: &str) -> Big { Big::from_bytes_be(&crate::encoding::hex_decode(s).unwrap()) }

pub fn p() -> Big { hex("FFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF") }
pub fn n() -> Big { hex("FFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551") }
fn a() -> Big { p().sub(&Big::from_u64(3)) }
#[cfg(test)]
fn b() -> Big { hex("5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B") }
fn gx() -> Big { hex("6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296") }
fn gy() -> Big { hex("4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5") }

#[derive(Clone, Debug)]
pub struct Point { pub x: Big, pub y: Big }
impl Point {
    pub fn generator() -> Self { Self { x: gx(), y: gy() } }
    #[cfg(test)]
    fn identity() -> Self { Self { x: Big::zero(), y: Big::zero() } }
    fn is_identity(&self) -> bool { self.x.is_zero() && self.y.is_zero() }
}

fn addm(a: &Big, b: &Big, m: &Big) -> Big { Big::add(a, b).div_rem2(m).1 }
fn subm(a: &Big, b: &Big, m: &Big) -> Big {
    if a.cmp(b) == std::cmp::Ordering::Less {
        Big::add(a, m).sub(b).div_rem2(m).1
    } else { a.sub(b) }
}
fn mulm(a: &Big, b: &Big, m: &Big) -> Big { a.mul(b).div_rem2(m).1 }
fn invm(a: &Big, m: &Big) -> Big { a.modinv(m).unwrap_or_else(Big::zero) }

/// Jacobian coordinates avoid a field inversion per point operation.
#[derive(Clone)]
struct JPoint { x: Big, y: Big, z: Big }
impl JPoint {
    fn identity() -> Self { Self { x: Big::one(), y: Big::one(), z: Big::zero() } }
    fn is_identity(&self) -> bool { self.z.is_zero() }
    fn affine(&self, m: &Big) -> Point {
        let zi = invm(&self.z, m);
        let zi2 = mulm(&zi, &zi, m);
        Point { x: mulm(&self.x, &zi2, m), y: mulm(&self.y, &mulm(&zi2, &zi, m), m) }
    }
}
fn j_double(p: &JPoint, m: &Big) -> JPoint {
    if p.is_identity() { return p.clone(); }
    let yy = mulm(&p.y, &p.y, m);
    let s = mulm(&Big::from_u64(4), &mulm(&p.x, &yy, m), m);
    let zz = mulm(&p.z, &p.z, m);
    let mm = addm(&mulm(&Big::from_u64(3), &mulm(&p.x, &p.x, m), m), &mulm(&a(), &mulm(&zz, &zz, m), m), m);
    let x3 = subm(&mulm(&mm, &mm, m), &mulm(&Big::from_u64(2), &s, m), m);
    let y3 = subm(&mulm(&mm, &subm(&s, &x3, m), m), &mulm(&Big::from_u64(8), &mulm(&yy, &yy, m), m), m);
    let z3 = mulm(&Big::from_u64(2), &mulm(&p.y, &p.z, m), m);
    JPoint { x: x3, y: y3, z: z3 }
}
fn j_add(p: &JPoint, q: &JPoint, m: &Big) -> JPoint {
    if p.is_identity() { return q.clone(); }
    if q.is_identity() { return p.clone(); }
    let z1z1 = mulm(&p.z, &p.z, m);
    let z2z2 = mulm(&q.z, &q.z, m);
    let u1 = mulm(&p.x, &z2z2, m);
    let u2 = mulm(&q.x, &z1z1, m);
    let s1 = mulm(&p.y, &mulm(&q.z, &z2z2, m), m);
    let s2 = mulm(&q.y, &mulm(&p.z, &z1z1, m), m);
    let h = subm(&u2, &u1, m);
    let r = subm(&s2, &s1, m);
    if h.is_zero() { return if r.is_zero() { j_double(p, m) } else { JPoint::identity() }; }
    let hh = mulm(&h, &h, m);
    let hhh = mulm(&hh, &h, m);
    let u1hh = mulm(&u1, &hh, m);
    let x3 = subm(&subm(&mulm(&r, &r, m), &hhh, m), &mulm(&Big::from_u64(2), &u1hh, m), m);
    let y3 = subm(&mulm(&r, &subm(&u1hh, &x3, m), m), &mulm(&s1, &hhh, m), m);
    let z3 = mulm(&mulm(&p.z, &q.z, m), &h, m);
    JPoint { x: x3, y: y3, z: z3 }
}
fn point_add(p1: &Point, p2: &Point, m: &Big) -> Point {
    let a = JPoint { x: p1.x.clone(), y: p1.y.clone(), z: Big::one() };
    let b = JPoint { x: p2.x.clone(), y: p2.y.clone(), z: Big::one() };
    j_add(&a, &b, m).affine(m)
}
fn point_mul(k: &Big, point: &Point, m: &Big) -> Point {
    let mut r = JPoint::identity();
    let mut base = JPoint { x: point.x.clone(), y: point.y.clone(), z: Big::one() };
    for i in 0..k.bit_len() {
        if k.bit(i) { r = j_add(&r, &base, m); }
        base = j_double(&base, m);
    }
    r.affine(m)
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
        let ord = n();
        if r.is_zero() || r.cmp(&ord) != std::cmp::Ordering::Less
            || s.is_zero() || s.cmp(&ord) != std::cmp::Ordering::Less { return false; }
        let z = Big::from_bytes_be(&sha256(msg));
        let w = invm(&s, &ord);
        let u1 = mulm(&z, &w, &ord);
        let u2 = mulm(&r, &w, &ord);
        let pt = point_add(&point_mul(&u1, &Point::generator(), &p()), &point_mul(&u2, &self.point, &p()), &p());
        if pt.is_identity() { return false; }
        pt.x.div_rem2(&ord).1.cmp(&r) == std::cmp::Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generator_on_curve() {
        let g = Point::generator();
        let lhs = mulm(&(&g.y * &g.y), &Big::one(), &p());
        let x2 = &(&g.x * &g.x);
        let rhs = addm(&addm(&mulm(x2, &g.x, &p()), &mulm(&a(), &g.x.clone(), &p()), &p()), &b(), &p());
        assert_eq!(lhs, rhs);
        let twice = point_mul(&Big::from_u64(2), &g, &p());
        assert_ne!(twice.x, g.x);
    }
}
