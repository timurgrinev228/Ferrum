//! ECDSA P-384 verification (NIST P-384, SHA-384) using the in-house bigint.

use crate::asn1;
use crate::bigint::Big;
use crate::sha512::sha384;

fn hex(s: &str) -> Big { Big::from_bytes_be(&crate::encoding::hex_decode(s).unwrap()) }
fn p() -> Big { hex("fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff") }
fn n() -> Big { hex("ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973") }
fn a() -> Big { p().sub(&Big::from_u64(3)) }
fn b() -> Big { hex("b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef") }
fn gx() -> Big { hex("aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7") }
fn gy() -> Big { hex("3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f") }

#[derive(Clone, Debug)]
pub struct Point { pub x: Big, pub y: Big }
impl Point {
    pub fn generator() -> Self { Self { x: gx(), y: gy() } }
    fn is_identity(&self) -> bool { self.x.is_zero() && self.y.is_zero() }
    fn identity() -> Self { Self { x: Big::zero(), y: Big::zero() } }
}
#[derive(Clone)]
struct J { x: Big, y: Big, z: Big }
impl J {
    fn identity() -> Self { Self { x: Big::one(), y: Big::one(), z: Big::zero() } }
    fn is_identity(&self) -> bool { self.z.is_zero() }
    fn affine(&self, m: &Big) -> Point {
        let zi = self.z.modinv(m).unwrap_or_else(Big::zero);
        let zi2 = mulm(&zi, &zi, m);
        Point { x: mulm(&self.x, &zi2, m), y: mulm(&self.y, &mulm(&zi2, &zi, m), m) }
    }
}
fn addm(a:&Big,b:&Big,m:&Big)->Big { Big::add(a,b).div_rem2(m).1 }
fn subm(a:&Big,b:&Big,m:&Big)->Big { if a.cmp(b)==std::cmp::Ordering::Less { Big::add(a,m).sub(b).div_rem2(m).1 } else { a.sub(b) } }
fn mulm(a:&Big,b:&Big,m:&Big)->Big { a.mul(b).div_rem2(m).1 }
fn invm(a:&Big,m:&Big)->Big { a.modinv(m).unwrap_or_else(Big::zero) }

fn jdouble(q:&J,m:&Big)->J {
    if q.is_identity() { return q.clone(); }
    let yy=mulm(&q.y,&q.y,m);
    let s=mulm(&Big::from_u64(4),&mulm(&q.x,&yy,m),m);
    let zz=mulm(&q.z,&q.z,m);
    let mm=addm(&mulm(&Big::from_u64(3),&mulm(&q.x,&q.x,m),m),&mulm(&a(),&mulm(&zz,&zz,m),m),m);
    let x3=subm(&mulm(&mm,&mm,m),&mulm(&Big::from_u64(2),&s,m),m);
    let y3=subm(&mulm(&mm,&subm(&s,&x3,m),m),&mulm(&Big::from_u64(8),&mulm(&yy,&yy,m),m),m);
    let z3=mulm(&Big::from_u64(2),&mulm(&q.y,&q.z,m),m);
    J{x:x3,y:y3,z:z3}
}
fn jadd(p:&J,q:&J,m:&Big)->J {
    if p.is_identity(){return q.clone();} if q.is_identity(){return p.clone();}
    let z1z1=mulm(&p.z,&p.z,m); let z2z2=mulm(&q.z,&q.z,m);
    let u1=mulm(&p.x,&z2z2,m); let u2=mulm(&q.x,&z1z1,m);
    let s1=mulm(&p.y,&mulm(&q.z,&z2z2,m),m); let s2=mulm(&q.y,&mulm(&p.z,&z1z1,m),m);
    let h=subm(&u2,&u1,m); let r=subm(&s2,&s1,m);
    if h.is_zero() { return if r.is_zero(){jdouble(p,m)}else{J::identity()}; }
    let hh=mulm(&h,&h,m); let hhh=mulm(&hh,&h,m); let u1hh=mulm(&u1,&hh,m);
    let x3=subm(&subm(&mulm(&r,&r,m),&hhh,m),&mulm(&Big::from_u64(2),&u1hh,m),m);
    let y3=subm(&mulm(&r,&subm(&u1hh,&x3,m),m),&mulm(&s1,&hhh,m),m);
    let z3=mulm(&mulm(&p.z,&q.z,m),&h,m);
    J{x:x3,y:y3,z:z3}
}
fn point_add(p:&Point,q:&Point,m:&Big)->Point {
    let a=J{x:p.x.clone(),y:p.y.clone(),z:Big::one()};
    let b=J{x:q.x.clone(),y:q.y.clone(),z:Big::one()};
    jadd(&a,&b,m).affine(m)
}
fn point_mul(k:&Big,pt:&Point,m:&Big)->Point {
    let mut r=J::identity(); let mut base=J{x:pt.x.clone(),y:pt.y.clone(),z:Big::one()};
    for i in 0..k.bit_len() {
        if k.bit(i) { r=jadd(&r,&base,m); }
        base=jdouble(&base,m);
    }
    r.affine(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generator_on_curve() {
        let m = p();
        let g = Point::generator();
        let lhs = mulm(&(&g.y * &g.y), &Big::one(), &m);
        let rhs = addm(&addm(&mulm(&(&g.x * &g.x), &g.x, &m), &mulm(&a(), &g.x, &m), &m), &b(), &m);
        assert_eq!(lhs, rhs);
    }
}

#[derive(Clone, Debug)]
pub struct P384PublicKey { pub point: Point }
impl P384PublicKey {
    pub fn from_spki(spki: &[u8]) -> Result<Self, asn1::DerError> {
        let t=asn1::one(spki)?;
        let parts=asn1::children(t.val)?;
        if parts.len()<2 { return Err(asn1::DerError("EC SPKI parts")); }
        let alg=asn1::children(parts[0].val)?;
        let curve=alg.get(1).and_then(|x| asn1::oid(*x).ok()).unwrap_or_default();
        if curve!="1.3.132.0.34" { return Err(asn1::DerError("not P-384")); }
        let bits=asn1::bit_string(parts[1])?;
        if bits.len()!=97 || bits[0]!=4 { return Err(asn1::DerError("bad EC point")); }
        Ok(Self{point:Point{x:Big::from_bytes_be(&bits[1..49]),y:Big::from_bytes_be(&bits[49..97])}})
    }
    pub fn verify_sha384(&self,msg:&[u8],sig:&[u8])->bool {
        let t=match asn1::one(sig){Ok(t)=>t,Err(_)=>return false};
        let nums=match asn1::children(t.val){Ok(v)=>v,Err(_)=>return false};
        if nums.len()<2 { return false; }
        let r=Big::from_bytes_be(&asn1::integer(nums[0]).unwrap_or_default());
        let s=Big::from_bytes_be(&asn1::integer(nums[1]).unwrap_or_default());
        let ord=n();
        if r.is_zero()||r.cmp(&ord)!=std::cmp::Ordering::Less||s.is_zero()||s.cmp(&ord)!=std::cmp::Ordering::Less { return false; }
        let z=Big::from_bytes_be(&sha384(msg));
        let w=invm(&s,&ord);
        let u1=mulm(&z,&w,&ord); let u2=mulm(&r,&w,&ord);
        let m=p();
        let pt=point_add(&point_mul(&u1,&Point::generator(),&m),&point_mul(&u2,&self.point,&m),&m);
        if pt.is_identity() { return false; }
        pt.x.div_rem2(&ord).1.cmp(&r)==std::cmp::Ordering::Equal
    }
}
