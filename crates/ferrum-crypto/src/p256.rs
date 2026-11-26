//! ECDSA P-256 signature verification with in-house bigint arithmetic.

use crate::asn1::{self, DerError};
use crate::bigint::Big;
use crate::sha256::sha256;

fn hex(s: &str) -> Big { Big::from_bytes_be(&crate::encoding::hex_decode(s).unwrap()) }

pub fn p() -> Big { hex("FFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF") }
pub fn n() -> Big { hex("FFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551") }
fn a() -> Big { p().sub(&Big::from_u64(3)) }
fn b() -> Big { hex("5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B") }
fn gx() -> Big { hex("6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296") }
fn gy() -> Big { hex("4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5") }

#[derive(Clone, Debug)]
pub struct Point { pub x: Big, pub y: Big }
impl Point {
    pub fn generator() -> Self { Self { x: gx(), y: gy() } }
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

fn point_add(p1: &Point, p2: &Point, curve: &Big) -> Point {
    if p1.is_identity() { return p2.clone(); }
    if p2.is_identity() { return p1.clone(); }
    let lambda = if p1.x.cmp(&p2.x) == std::cmp::Ordering::Equal {
        if p1.y.cmp(&p2.y) == std::cmp::Ordering::Equal {
            let num = addm(&mulm(&(&(&p1.x * &p1.x)), &Big::from_u64(3), curve), &a(), curve);
            let den = invm(&mulm(&p1.y, &Big::from_u64(2), curve), curve);
            mulm(&num, &den, curve)
        } else { return Point::identity(); }
    } else {
        let num = subm(&p2.y, &p1.y, curve);
        let den = invm(&subm(&p2.x, &p1.x, curve), curve);
        mulm(&num, &den, curve)
    };
    let x3 = subm(&subm(&mulm(&lambda, &lambda, curve), &p1.x, curve), &p2.x, curve);
    let y3 = subm(&mulm(&lambda, &subm(&p1.x, &x3, curve), curve), &p1.y, curve);
    Point { x: x3, y: y3 }
}

fn point_mul(k: &Big, point: &Point, curve: &Big) -> Point {
    let mut r = Point::identity();
    let mut base = point.clone();
    for i in 0..k.bit_len() {
        if k.bit(i) { r = point_add(&r, &base, curve); }
        base = point_add(&base, &base, curve);
    }
    r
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
