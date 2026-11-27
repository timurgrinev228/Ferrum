//! X25519 (RFC 7748) over the in-house field arithmetic (2^255-19).
//!
//! Field elements use radix 2^32 (8 limbs). All arithmetic is stack-only:
//! no heap allocations in the Montgomery ladder.

/// Canonical field element, radix 2^32, little-endian limbs, value < p.
type Fe = [u32; 8];

const MASK: u128 = 0xffff_ffff;
const P: Fe = [
    0xffff_ffed, 0xffff_ffff, 0xffff_ffff, 0xffff_ffff,
    0xffff_ffff, 0xffff_ffff, 0xffff_ffff, 0x7fff_ffff,
];
const A24: Fe = [121665, 0, 0, 0, 0, 0, 0, 0];

fn ge(a: &Fe, b: &Fe) -> bool {
    let mut gt = 0u32;
    let mut eq = 1u32;
    for i in (0..8).rev() {
        gt |= eq & (a[i] > b[i]) as u32;
        eq &= (a[i] == b[i]) as u32;
    }
    gt != 0
}

/// Branchless conditional subtraction: a -= b if flag == 1.
fn cond_sub_assign(a: &mut Fe, b: &Fe, flag: u32) {
    let m = 0u32.wrapping_sub(flag & 1);
    let mut d = [0u32; 8];
    let mut borrow = 0u64;
    for i in 0..8 {
        let ai = a[i] as u64;
        let bi = (b[i] & m) as u64 + borrow;
        let next = (ai < bi) as u64;
        d[i] = ai.wrapping_sub(bi).wrapping_add(next << 32) as u32;
        borrow = next;
    }
    for i in 0..8 {
        a[i] = (a[i] & !m) | (d[i] & m);
    }
}

/// Propagate carries, fold limbs >= 8 back with 2^256 ≡ 38 (mod p),
/// then reduce to the canonical representative.
fn reduce(mut a: [u128; 17]) -> Fe {
    loop {
        for i in 0..16 {
            let carry = a[i] >> 32;
            a[i] &= MASK;
            a[i + 1] += carry;
        }
        let mut high = false;
        for i in 8..=16 {
            if a[i] != 0 {
                high = true;
                a[i - 8] += a[i] * 38;
                a[i] = 0;
            }
        }
        if !high { break; }
    }
    let mut r = [0u32; 8];
    for i in 0..8 { r[i] = a[i] as u32; }
    // r < 2^256 and 3*p > 2^256, so two conditional subtractions suffice.
    for _ in 0..2 {
        let flag = ge(&r, &P) as u32;
        cond_sub_assign(&mut r, &P, flag);
    }
    r
}

fn add(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0u128; 17];
    for i in 0..8 { t[i] = a[i] as u128 + b[i] as u128; }
    reduce(t)
}

fn sub(a: &Fe, b: &Fe) -> Fe {
    // p - b, limb-wise with borrow, then + a. b is canonical so no final borrow.
    let mut d = [0u128; 8];
    let mut borrow = 0i64;
    for i in 0..8 {
        let v = P[i] as i64 - b[i] as i64 - borrow;
        if v < 0 {
            d[i] = (v + (1i64 << 32)) as u128;
            borrow = 1;
        } else {
            d[i] = v as u128;
            borrow = 0;
        }
    }
    let mut t = [0u128; 17];
    for i in 0..8 { t[i] = a[i] as u128 + d[i]; }
    reduce(t)
}

fn mul(a: &Fe, b: &Fe) -> Fe {
    let mut acc = [0u128; 17];
    for i in 0..8 {
        let ai = a[i] as u128;
        for j in 0..8 {
            acc[i + j] += ai * b[j] as u128;
        }
    }
    reduce(acc)
}

fn sq(a: &Fe) -> Fe {
    let mut acc = [0u128; 17];
    for i in 0..8 {
        let ai = a[i] as u128;
        acc[2 * i] += ai * ai;
        for j in (i + 1)..8 {
            acc[i + j] += 2 * ai * a[j] as u128;
        }
    }
    reduce(acc)
}

fn inv(a: &Fe) -> Fe {
    // p - 2 = 2^255 - 21, radix 2^32 limbs.
    let e: Fe = [
        0xffff_ffeb, 0xffff_ffff, 0xffff_ffff, 0xffff_ffff,
        0xffff_ffff, 0xffff_ffff, 0xffff_ffff, 0x7fff_ffff,
    ];
    let mut r = fe_one();
    let base = *a;
    for i in (0..8).rev() {
        let limb = e[i];
        for bit in (0..32).rev() {
            r = sq(&r);
            if (limb >> bit) & 1 != 0 { r = mul(&r, &base); }
        }
    }
    r
}

fn from_bytes(b: &[u8; 32]) -> Fe {
    let mut f = [0u32; 8];
    for i in 0..8 {
        let j = 4 * i;
        f[i] = u32::from_le_bytes([b[j], b[j + 1], b[j + 2], b[j + 3]]);
    }
    f[7] &= 0x7fff_ffff; // RFC 7748: mask the most significant bit of u.
    reduce({
        let mut t = [0u128; 17];
        t[..8].copy_from_slice(&[f[0] as u128, f[1] as u128, f[2] as u128, f[3] as u128,
                                 f[4] as u128, f[5] as u128, f[6] as u128, f[7] as u128]);
        t
    })
}

fn to_bytes(f: &Fe) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[4 * i..4 * i + 4].copy_from_slice(&f[i].to_le_bytes());
    }
    out
}

fn cswap(a: &mut Fe, b: &mut Fe, swap: u32) {
    let m = 0u32.wrapping_sub(swap);
    for i in 0..8 {
        let t = m & (a[i] ^ b[i]);
        a[i] ^= t;
        b[i] ^= t;
    }
}

fn fe_one() -> Fe { let mut f = [0u32; 8]; f[0] = 1; f }

pub fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let x1 = from_bytes(point);
    let (mut x2, mut z2, mut x3, mut z3): (Fe, Fe, Fe, Fe) =
        (fe_one(), [0u32; 8], x1, fe_one());
    let mut swap = 0u32;
    for t in (0..255).rev() {
        let kt = ((k[t / 8] >> (t % 8)) & 1) as u32;
        swap ^= kt;
        cswap(&mut x2, &mut x3, swap);
        cswap(&mut z2, &mut z3, swap);
        swap = kt;

        let a = add(&x2, &z2);
        let aa = sq(&a);
        let b = sub(&x2, &z2);
        let bb = sq(&b);
        let e = sub(&aa, &bb);
        let c = add(&x3, &z3);
        let d = sub(&x3, &z3);
        let da = mul(&d, &a);
        let cb = mul(&c, &b);

        x3 = sq(&add(&da, &cb));
        z3 = mul(&x1, &sq(&sub(&da, &cb)));
        x2 = mul(&aa, &bb);
        z2 = mul(&e, &add(&aa, &mul(&A24, &e)));
    }
    cswap(&mut x2, &mut x3, swap);
    cswap(&mut z2, &mut z3, swap);
    to_bytes(&mul(&x2, &inv(&z2)))
}

pub const X25519_BASEPOINT: [u8; 32] = [9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

pub fn key_pair(seed: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    (x25519(seed, &X25519_BASEPOINT), *seed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::hex_decode;
    use crate::sha256::hex;

    fn key(s: &str) -> [u8; 32] { hex_decode(s).unwrap().try_into().unwrap() }

    #[test]
    fn rfc7748_vectors() {
        assert_eq!(hex(&x25519(
            &key("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4"),
            &key("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c"))),
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552");
        assert_eq!(hex(&x25519(
            &key("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d"),
            &key("e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493"))),
            "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957");
    }

    #[test]
    fn rfc7748_diffie_hellman() {
        let a = key("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let b = key("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        let apub = x25519(&a, &X25519_BASEPOINT);
        let bpub = x25519(&b, &X25519_BASEPOINT);
        assert_eq!(hex(&apub), "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
        assert_eq!(hex(&bpub), "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
        let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
        assert_eq!(hex(&x25519(&a, &bpub)), shared);
        assert_eq!(hex(&x25519(&b, &apub)), shared);
    }

    #[test]
    fn rfc7748_iterated_once() {
        let mut k = X25519_BASEPOINT;
        let u = key("0900000000000000000000000000000000000000000000000000000000000000");
        k = x25519(&k, &u);
        assert_eq!(hex(&k), "422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079");
    }

    #[test]
    fn shared_secret() {
        let (apub, _) = key_pair(&[1u8; 32]);
        let (bpub, _) = key_pair(&[2u8; 32]);
        assert_eq!(x25519(&[1u8; 32], &bpub), x25519(&[2u8; 32], &apub));
    }
}
