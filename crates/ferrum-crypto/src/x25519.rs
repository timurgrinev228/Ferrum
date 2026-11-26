//! X25519 (RFC 7748) over the in-house field arithmetic (2^255-19).

/// Fixed-width little-endian field element, radix 2^8.
type Fe = [u8; 32];

fn p() -> [u8; 32] {
    let mut p = [255u8; 32];
    p[0] = 237;
    p[31] = 127;
    p
}

fn cmp(a: &Fe, b: &Fe) -> std::cmp::Ordering {
    for i in (0..32).rev() {
        match a[i].cmp(&b[i]) {
            std::cmp::Ordering::Equal => {}
            o => return o,
        }
    }
    std::cmp::Ordering::Equal
}

/// Reduce a nonnegative 256-bit (possibly wider) big number modulo p.
fn from_wide(v: &[u32]) -> Fe {
    let mut a = vec![0u32; v.len().max(33)];
    a[..v.len()].copy_from_slice(v);
    // Normalise to base 2^8, then fold every limb at index >= 32 back into
    // limb (i - 32). Since 2^256 ≡ 38 (mod p), limb i contributes hi*38
    // at limb i-32; folding to limb 0 would be wrong.
    loop {
        for i in 0..a.len() - 1 {
            let carry = a[i] >> 8;
            a[i] &= 255;
            a[i + 1] += carry;
        }
        let last = a.len() - 1;
        if a[last] >> 8 != 0 {
            let carry = a[last] >> 8;
            a[last] &= 255;
            let target = if last >= 32 { last - 32 } else { 0 };
            a[target] += carry * 38;
            continue;
        }
        if a.len() == 32 { break; }
        let hi = a.pop().unwrap(); // index was a.len() after pop
        let idx = a.len();
        a[idx - 32] += hi * 38;
    }
    let mut r: Fe = a[..32].iter().map(|&x| (x & 255) as u8).collect::<Vec<_>>().try_into().unwrap();
    let pv = p();
    while cmp(&r, &pv) != std::cmp::Ordering::Less {
        let mut borrow = 0i16;
        for i in 0..32 {
            let x = r[i] as i16 - pv[i] as i16 - borrow;
            r[i] = x as u8;
            borrow = (x >> 8) & 1;
        }
    }
    r[31] &= 0x7f;
    r
}

fn add(a: &Fe, b: &Fe) -> Fe {
    let mut v = vec![0u32; 33];
    for i in 0..32 { v[i] = a[i] as u32 + b[i] as u32; }
    from_wide(&v)
}

fn sub(a: &Fe, b: &Fe) -> Fe {
    let pv = p();
    let mut r = [0u8; 32];
    let mut borrow = 0i16;
    for i in 0..32 {
        let v = a[i] as i16 - b[i] as i16 - borrow;
        r[i] = v as u8;
        borrow = (v >> 8) & 1;
    }
    if borrow != 0 {
        let mut carry = 0i16;
        for i in 0..32 {
            let v = r[i] as i16 + pv[i] as i16 + carry;
            r[i] = v as u8;
            carry = v >> 8;
        }
    }
    r
}

fn mul(a: &Fe, b: &Fe) -> Fe {
    let mut acc = vec![0u32; 64];
    for i in 0..32 {
        for j in 0..32 {
            acc[i + j] += a[i] as u32 * b[j] as u32;
        }
    }
    from_wide(&acc)
}
fn sq(a: &Fe) -> Fe { mul(a, a) }

fn inv(a: &Fe) -> Fe {
    // exponent p-2 = 2^255 - 21
    let mut e = p();
    e[0] = 235; // p[0] = 237; subtract 2 with borrow
    e[1] = 255;
    let mut r: Fe = [0u8; 32];
    r[0] = 1;
    let mut base = *a;
    for byte in e.iter().rev() {
        for bit in (0..8).rev() {
            r = sq(&r);
            if (byte >> bit) & 1 != 0 { r = mul(&r, &base); }
        }
    }
    r
}

fn cswap(a: &mut Fe, b: &mut Fe, swap: u8) {
    let m = 0u8.wrapping_sub(swap);
    for i in 0..32 {
        let t = m & (a[i] ^ b[i]);
        a[i] ^= t;
        b[i] ^= t;
    }
}

fn fe_one() -> Fe { let mut f = [0u8; 32]; f[0] = 1; f }

pub fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let mut x1 = *point;
    x1[31] &= 0x7f;
    let (mut x2, mut z2, mut x3, mut z3): (Fe, Fe, Fe, Fe) = (fe_one(), [0u8; 32], x1, fe_one());
    let mut swap = 0u8;
    let mut e121665 = [0u8; 32];
    e121665[0] = 0x41; e121665[1] = 0xdb; e121665[2] = 0x01; // 121665
    for t in (0..255).rev() {
        let kt = (k[t / 8] >> (t % 8)) & 1;
        swap ^= kt;
        cswap(&mut x2, &mut x3, swap);
        cswap(&mut z2, &mut z3, swap);
        swap = kt;
        let aa = sq(&add(&x2, &z2));
        let bb = sq(&sub(&x2, &z2));
        let e = sub(&aa, &bb);
        let da = mul(&sub(&x3, &z3), &add(&x2, &z2));
        let cb = mul(&add(&x3, &z3), &sub(&x2, &z2));
        x3 = sq(&add(&da, &cb));
        z3 = mul(&x1, &sq(&sub(&da, &cb)));
        x2 = mul(&aa, &bb);
        z2 = mul(&e, &add(&aa, &mul(&e121665, &e)));
    }
    cswap(&mut x2, &mut x3, swap);
    cswap(&mut z2, &mut z3, swap);
    mul(&x2, &inv(&z2))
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
    fn shared_secret() {
        let (apub, _) = key_pair(&[1u8; 32]);
        let (bpub, _) = key_pair(&[2u8; 32]);
        assert_eq!(x25519(&[1u8; 32], &bpub), x25519(&[2u8; 32], &apub));
    }
}
