//! ECDSA P-384 verification (NIST P-384, SHA-384) using the in-house bigint.

use crate::asn1;
use crate::bigint::Big;
use crate::sha512::sha384;
use std::cmp::Ordering;

fn hex(s: &str) -> Big { Big::from_bytes_be(&crate::encoding::hex_decode(s).unwrap()) }
fn p() -> Big { hex("fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff") }
fn n() -> Big { hex("ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973") }
fn a() -> Big { p().sub(&Big::from_u64(3)) }
#[cfg(test)]
fn b() -> Big { hex("b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef") }
fn gx() -> Big { hex("aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7") }
fn gy() -> Big { hex("3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f") }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Point { pub x: Big, pub y: Big }
impl Point {
    pub fn generator() -> Self { Self { x: gx(), y: gy() } }
    fn is_identity(&self) -> bool { self.x.is_zero() && self.y.is_zero() }
}

#[allow(dead_code)] // P-384 arithmetic kept for upcoming curves
fn addm(a: &Big, b: &Big, m: &Big) -> Big {
    let s = Big::add(a, b);
    if s.cmp(m) != Ordering::Less { s.sub(m) } else { s }
}
fn subm(a: &Big, b: &Big, m: &Big) -> Big {
    if a.cmp(b) == Ordering::Less { Big::add(a, m).sub(b) } else { a.sub(b) }
}
fn mulm(a: &Big, b: &Big, m: &Big) -> Big { a.mul(b).div_rem2(m).1 }

/// Extended binary GCD: O(bits) shifts/adds instead of a modular exponentiation.
fn invm(a: &Big, m: &Big) -> Big {
    if a.is_zero() { return Big::zero(); }
    let mut u = a.div_rem2(m).1;
    let mut v = m.clone();
    let mut x = Big::one();
    let mut y = Big::zero();
    let one = Big::one();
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

// ----- Montgomery field arithmetic over P-384 (12 x u32 limbs, little endian) -----

const L: usize = 12;
type F = [u32; L];

fn cmp_limbs(a: &[u32], b: &[u32]) -> Ordering {
    for i in (0..a.len()).rev() { match a[i].cmp(&b[i]) { Ordering::Equal => {}, o => return o } }
    Ordering::Equal
}
fn sub_limbs(a: &[u32], b: &[u32]) -> F {
    let mut out = [0u32; L];
    let mut borrow = 0i64;
    for i in 0..L {
        let v = a[i] as i64 - b[i] as i64 - borrow;
        out[i] = v as u32;
        borrow = if v < 0 { 1 } else { 0 };
    }
    out
}
fn sub13(a: &[u32; L + 1], b: &[u32]) -> [u32; L + 1] {
    let mut out = *a;
    let mut borrow = 0i64;
    for i in 0..L {
        let v = a[i] as i64 - b[i] as i64 - borrow;
        out[i] = v as u32;
        borrow = if v < 0 { 1 } else { 0 };
    }
    out[L] -= borrow as u32;
    out
}

struct Mont {
    pbig: Big,
    p: F,
    p13: [u32; L + 1],
    p0inv: u32,
    r2: F,
    one: F,
    two: F,
    three: F,
    four: F,
    eight: F,
    a: F,
}
impl Mont {
    fn new() -> Self {
        let pbig = p();
        let p = limbs(&pbig);
        let mut p13 = [0u32; L + 1];
        p13[..L].copy_from_slice(&p);
        let mut inv = p[0];
        for _ in 0..5 { inv = inv.wrapping_mul(2u32.wrapping_sub(p[0].wrapping_mul(inv))); }
        let p0inv = 0u32.wrapping_sub(inv);
        let mut two_pow = vec![0u8; 97];
        two_pow[0] = 1; // 2^768
        let r2 = limbs(&Big::from_bytes_be(&two_pow).div_rem2(&pbig).1);
        let one_raw = { let mut f = [0u32; L]; f[0] = 1; f };
        let one = Self::mul_limbs(&one_raw, &r2, &p, &p13, p0inv);
        let two = Self::mul_limbs(&Self::from_u64_limbs(2), &r2, &p, &p13, p0inv);
        let three = Self::mul_limbs(&Self::from_u64_limbs(3), &r2, &p, &p13, p0inv);
        let four = Self::mul_limbs(&Self::from_u64_limbs(4), &r2, &p, &p13, p0inv);
        let eight = Self::mul_limbs(&Self::from_u64_limbs(8), &r2, &p, &p13, p0inv);
        let a = Self::mul_limbs(&limbs(&a()), &r2, &p, &p13, p0inv);
        Self { pbig, p, p13, p0inv, r2, one, two, three, four, eight, a }
    }
    fn from_u64_limbs(v: u64) -> F { let mut f = [0u32; L]; f[0] = v as u32; f[1] = (v >> 32) as u32; f }
    fn mul_limbs(x: &F, y: &F, p: &F, p13: &[u32; L + 1], p0inv: u32) -> F {
        let mut t = [0u32; 2 * L + 2];
        for i in 0..L {
            let mut carry = 0u64;
            for j in 0..L {
                let v = t[i + j] as u64 + x[i] as u64 * y[j] as u64 + carry;
                t[i + j] = v as u32;
                carry = v >> 32;
            }
            let mut k = i + L;
            while carry != 0 && k < t.len() {
                let v = t[k] as u64 + carry;
                t[k] = v as u32;
                carry = v >> 32;
                k += 1;
            }
            let mi = t[i].wrapping_mul(p0inv);
            carry = 0;
            for j in 0..L {
                let v = t[i + j] as u64 + mi as u64 * p[j] as u64 + carry;
                t[i + j] = v as u32;
                carry = v >> 32;
            }
            let mut k = i + L;
            while carry != 0 && k < t.len() {
                let v = t[k] as u64 + carry;
                t[k] = v as u32;
                carry = v >> 32;
                k += 1;
            }
        }
        let mut s = [0u32; L + 1];
        s[..L].copy_from_slice(&t[L..2 * L]);
        s[L] = t[2 * L]; // 2^384 carry must be reduced too
        while cmp_limbs(&s, p13) != Ordering::Less { s = sub13(&s, p); }
        let mut out = [0u32; L];
        out.copy_from_slice(&s[..L]);
        out
    }
    fn mul(&self, x: &F, y: &F) -> F { Self::mul_limbs(x, y, &self.p, &self.p13, self.p0inv) }
    fn add(&self, x: &F, y: &F) -> F {
        let mut s = [0u32; L + 1];
        let mut carry = 0u64;
        for i in 0..L {
            let v = x[i] as u64 + y[i] as u64 + carry;
            s[i] = v as u32;
            carry = v >> 32;
        }
        s[L] = carry as u32;
        while cmp_limbs(&s, &self.p13) != Ordering::Less { s = sub13(&s, &self.p); }
        let mut out = [0u32; L];
        out.copy_from_slice(&s[..L]);
        out
    }
    fn sub(&self, x: &F, y: &F) -> F {
        if cmp_limbs(x, y) != Ordering::Less { return sub_limbs(x, y); }
        let mut s = [0u32; L + 1];
        let mut carry = 0u64;
        for i in 0..L {
            let v = x[i] as u64 + self.p[i] as u64 + carry;
            s[i] = v as u32;
            carry = v >> 32;
        }
        s[L] = carry as u32;
        let mut borrow = 0i64;
        for i in 0..L {
            let v = s[i] as i64 - y[i] as i64 - borrow;
            s[i] = v as u32;
            borrow = if v < 0 { 1 } else { 0 };
        }
        s[L] -= borrow as u32;
        if cmp_limbs(&s, &self.p13) != Ordering::Less { s = sub13(&s, &self.p); }
        let mut out = [0u32; L];
        out.copy_from_slice(&s[..L]);
        out
    }
    fn to_mont(&self, v: &Big) -> F {
        let raw = limbs(&v.div_rem2(&self.pbig).1);
        self.mul(&raw, &self.r2)
    }
    fn from_mont(&self, v: &F) -> Big {
        let mut raw = [0u32; L];
        raw.copy_from_slice(&self.mul(v, &Self::from_u64_limbs(1)));
        let mut bytes = vec![0u8; 48];
        for i in 0..L {
            let x = raw[i];
            for j in 0..4 { bytes[44 - 4 * i + j] = (x >> (24 - 8 * j)) as u8; }
        }
        Big::from_bytes_be(&bytes)
    }
    fn point(&self, p: &Point) -> MPoint { MPoint { x: self.to_mont(&p.x), y: self.to_mont(&p.y) } }
    fn affine_mont(&self, q: &MJ) -> MPoint {
        let zi = self.to_mont(&invm(&self.from_mont(&q.z), &self.pbig));
        let zi2 = self.mul(&zi, &zi);
        MPoint { x: self.mul(&q.x, &zi2), y: self.mul(&q.y, &self.mul(&zi2, &zi)) }
    }
    fn affine(&self, q: &MJ) -> Point {
        let r = self.affine_mont(q);
        Point { x: self.from_mont(&r.x), y: self.from_mont(&r.y) }
    }
    fn double(&self, q: &MJ) -> MJ {
        if q.z == [0u32; L] { return q.clone(); }
        let yy = self.mul(&q.y, &q.y);
        let s = self.mul(&self.four, &self.mul(&q.x, &yy));
        let zz = self.mul(&q.z, &q.z);
        let mm = self.add(&self.mul(&self.three, &self.mul(&q.x, &q.x)),
                          &self.mul(&self.a, &self.mul(&zz, &zz)));
        let x3 = self.sub(&self.mul(&mm, &mm), &self.mul(&self.two, &s));
        let y3 = self.sub(&self.mul(&mm, &self.sub(&s, &x3)),
                          &self.mul(&self.eight, &self.mul(&yy, &yy)));
        let z3 = self.mul(&self.two, &self.mul(&q.y, &q.z));
        MJ { x: x3, y: y3, z: z3 }
    }
    /// Jacobian + affine: z2 = 1 removes four field multiplications per addition.
    fn add_mixed(&self, p: &MJ, q: &MPoint) -> MJ {
        if p.z == [0u32; L] { return MJ { x: q.x, y: q.y, z: self.one }; }
        let z1z1 = self.mul(&p.z, &p.z);
        let u2 = self.mul(&q.x, &z1z1);
        let s2 = self.mul(&q.y, &self.mul(&p.z, &z1z1));
        let h = self.sub(&u2, &p.x);
        let r = self.sub(&s2, &p.y);
        if h == [0u32; L] { return if r == [0u32; L] { self.double(p) } else { MJ { x: self.one, y: self.one, z: [0u32; L] } }; }
        let hh = self.mul(&h, &h);
        let hhh = self.mul(&hh, &h);
        let u1hh = self.mul(&p.x, &hh);
        let x3 = self.sub(&self.sub(&self.mul(&r, &r), &hhh), &self.mul(&self.two, &u1hh));
        let y3 = self.sub(&self.mul(&r, &self.sub(&u1hh, &x3)), &self.mul(&p.y, &hhh));
        let z3 = self.mul(&p.z, &h);
        MJ { x: x3, y: y3, z: z3 }
    }
    fn shamir(&self, u1: &Big, p1: &Point, u2: &Big, p2: &Point) -> Point {
        let q1 = self.point(p1);
        let q2 = self.point(p2);
        let both = self.affine_mont(&self.add_mixed(&MJ { x: q1.x, y: q1.y, z: self.one }, &q2));
        let bits = u1.bit_len().max(u2.bit_len());
        let mut r = MJ { x: self.one, y: self.one, z: [0u32; L] };
        for i in (0..bits).rev() {
            r = self.double(&r);
            r = match (u1.bit(i), u2.bit(i)) {
                (true, true) => self.add_mixed(&r, &both),
                (true, false) => self.add_mixed(&r, &q1),
                (false, true) => self.add_mixed(&r, &q2),
                (false, false) => r,
            };
        }
        self.affine(&r)
    }
}

#[derive(Clone, Copy)]
struct MPoint { x: F, y: F }
#[derive(Clone)]
struct MJ { x: F, y: F, z: F }

fn limbs(v: &Big) -> F {
    let bytes = v.to_bytes_be_pad(48);
    let mut out = [0u32; L];
    for i in 0..L {
        let mut x = 0u32;
        for j in 0..4 { x = (x << 8) | bytes[44 - 4 * i + j] as u32; }
        out[i] = x;
    }
    out
}

// Big-affine helpers retained for key parsing and the curve tests.
#[allow(dead_code)] // P-384 arithmetic kept for upcoming curves
fn point_add(p: &Point, q: &Point, m: &Big) -> Point {
    let mont = Mont::new();
    let _ = m;
    mont.affine(&mont.add_mixed(&MJ { x: mont.to_mont(&p.x), y: mont.to_mont(&p.y), z: mont.one },
                               &mont.point(q)))
}
#[allow(dead_code)] // P-384 arithmetic kept for upcoming curves
fn point_mul(k: &Big, pt: &Point, m: &Big) -> Point {
    let mont = Mont::new();
    let _ = m;
    let q = mont.point(pt);
    let mut r = MJ { x: mont.one, y: mont.one, z: [0u32; L] };
    for i in (0..k.bit_len()).rev() {
        r = mont.double(&r);
        if k.bit(i) { r = mont.add_mixed(&r, &q); }
    }
    mont.affine(&r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;

    #[test]
    fn mont_arithmetic() {
        let m = Mont::new();
        let v = hex("1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef");
        assert_eq!(m.from_mont(&m.to_mont(&v)), v);
        let x = m.to_mont(&Big::from_u64(7));
        let y = m.to_mont(&Big::from_u64(11));
        assert_eq!(m.from_mont(&m.mul(&x, &y)), Big::from_u64(77));
        assert_eq!(m.from_mont(&m.add(&x, &y)), Big::from_u64(18));
        assert_eq!(m.from_mont(&m.sub(&x, &y)), p().sub(&Big::from_u64(4)));
        assert_eq!(m.from_mont(&m.sub(&y, &x)), Big::from_u64(4));
        let g = Point::generator();
        let gx = m.to_mont(&g.x); let gy = m.to_mont(&g.y);
        assert_eq!(m.from_mont(&m.mul(&gx, &gy)), mulm(&g.x, &g.y, &p()));
        assert_eq!(m.from_mont(&m.sub(&gx, &gy)), subm(&g.x, &g.y, &p()));
        assert_eq!(m.from_mont(&m.add(&gx, &gy)), addm(&g.x, &g.y, &p()));
        // Large products carry into limb 12; that carry must be reduced mod p.
        assert_eq!(m.from_mont(&m.mul(&m.to_mont(&v), &m.to_mont(&v))), mulm(&v, &v, &p()));
    }

    #[test]
    fn generator_on_curve() {
        let m = p();
        let g = Point::generator();
        let lhs = mulm(&(&g.y * &g.y), &Big::one(), &m);
        let rhs = addm(&addm(&mulm(&(&g.x * &g.x), &g.x, &m), &mulm(&a(), &g.x, &m), &m), &b(), &m);
        assert_eq!(lhs, rhs);
    }

    #[test]
    fn scalar_mul_and_shamir() {
        let m = p();
        let g = Point::generator();
        let twice = point_mul(&Big::from_u64(2), &g, &m);
        let three = point_mul(&Big::from_u64(3), &g, &m);
        let five = point_mul(&Big::from_u64(5), &g, &m);
        let expected2 = Point {
            x: hex("08d999057ba3d2d969260045c55b97f089025959a6f434d651d207d19fb96e9e4fe0e86ebe0e64f85b96a9c75295df61"),
            y: hex("8e80f1fa5b1b3cedb7bfe8dffd6dba74b275d875bc6cc43e904e505f256ab4255ffd43e94d39e22d61501e700a940e80"),
        };
        let expected5 = Point {
            x: hex("11de24a2c251c777573cac5ea025e467f208e51dbff98fc54f6661cbe56583b037882f4a1ca297e60abcdbc3836d84bc"),
            y: hex("8fa696c77440f92d0f5837e90a00e7c5284b447754d5dee88c986533b6901aeb3177686d0ae8fb33184414abe6c1713a"),
        };
        assert_eq!(twice, expected2);
        assert_eq!(five, expected5);
        for pt in [&g, &twice, &three, &five] {
            let lhs = mulm(&(&pt.y * &pt.y), &Big::one(), &m);
            let rhs = addm(&addm(&mulm(&(&pt.x * &pt.x), &pt.x, &m), &mulm(&a(), &pt.x, &m), &m), &b(), &m);
            assert_eq!(lhs, rhs);
        }
        assert_eq!(point_add(&twice, &three, &m), five);
        let mont = Mont::new();
        assert_eq!(mont.shamir(&Big::from_u64(2), &g, &Big::from_u64(3), &g), five);
    }

    #[test]
    fn ecdsa_verify_vector() {
        let msg = b"ferrum p384 verification vector";
        let spki = hex_decode("3076301006072a8648ce3d020106052b8104002203620004c51af870b75654242b4a80e0e4b4f2e04986fdc5b3129c2057f2d3d05942e57fc8074a57e3bdb70c13c913790b1587ac7618ee282842c61106ebff5136e1f61cc08247ee06c40bd63ba46db4d7161c6aaafb3ec8b9101c1c857c62c024b57085").unwrap();
        let sig = hex_decode("306402306030fe2e6c2a986ce7e07a2771b2a71e907d0e83ba3d9c13357db2d031bf08fc7f38ac9d1ca5b8be43c90445088d3bfd0230388c3e5b62352ea1ae1516ded2087fa82d12c9a15e435a3a95cc39a1495d48c304ede242898d22f674060295c781bea6").unwrap();
        let key = P384PublicKey::from_spki(&spki).unwrap();
        assert!(key.verify_sha384(msg, &sig));
        let mut bad_sig = sig.clone();
        bad_sig[60] ^= 1;
        assert!(!key.verify_sha384(msg, &bad_sig));
        assert!(!key.verify_sha384(b"ferrum p384 verification vectoR", &sig));
    }

    #[test]
    fn modular_inverse() {
        let m = n();
        let x = hex("c7634d81f4372ddf581a0db248b0a77aecec196accc52974");
        assert_eq!(mulm(&x, &invm(&x, &m), &m), Big::one());
    }
}

#[derive(Clone, Debug)]
pub struct P384PublicKey { pub point: Point }
impl P384PublicKey {
    pub fn from_spki(spki: &[u8]) -> Result<Self, asn1::DerError> {
        let t = asn1::one(spki)?;
        let parts = asn1::children(t.val)?;
        if parts.len() < 2 { return Err(asn1::DerError("EC SPKI parts")); }
        let alg = asn1::children(parts[0].val)?;
        let curve = alg.get(1).and_then(|x| asn1::oid(*x).ok()).unwrap_or_default();
        if curve != "1.3.132.0.34" { return Err(asn1::DerError("not P-384")); }
        let bits = asn1::bit_string(parts[1])?;
        if bits.len() != 97 || bits[0] != 4 { return Err(asn1::DerError("bad EC point")); }
        Ok(Self { point: Point { x: Big::from_bytes_be(&bits[1..49]), y: Big::from_bytes_be(&bits[49..97]) } })
    }
    pub fn verify_sha384(&self, msg: &[u8], sig: &[u8]) -> bool {
        let t = match asn1::one(sig) { Ok(t) => t, Err(_) => return false };
        let nums = match asn1::children(t.val) { Ok(v) => v, Err(_) => return false };
        if nums.len() < 2 { return false; }
        let r = Big::from_bytes_be(&asn1::integer(nums[0]).unwrap_or_default());
        let s = Big::from_bytes_be(&asn1::integer(nums[1]).unwrap_or_default());
        let ord = n();
        if r.is_zero() || r.cmp(&ord) != Ordering::Less
            || s.is_zero() || s.cmp(&ord) != Ordering::Less { return false; }
        let z = Big::from_bytes_be(&sha384(msg));
        let w = invm(&s, &ord);
        let u1 = mulm(&z, &w, &ord);
        let u2 = mulm(&r, &w, &ord);
        let pt = Mont::new().shamir(&u1, &Point::generator(), &u2, &self.point);
        if pt.is_identity() { return false; }
        pt.x.div_rem2(&ord).1.cmp(&r) == Ordering::Equal
    }
}
