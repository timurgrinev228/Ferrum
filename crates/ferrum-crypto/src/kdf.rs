//! HMAC, HKDF, PBKDF2 over the in-house SHA-256.

use crate::sha256::{Sha256, sha256};

/// HMAC-SHA256 context with the key schedule and both pads precomputed once.
/// Every `digest` only hashes the message tail, so repeated messages under the
/// same key (HKDF blocks, PBKDF2 rounds) never redo key expansion.
struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl HmacSha256 {
    fn new(key: &[u8]) -> Self {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..32].copy_from_slice(&sha256(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..64 {
            ipad[i] ^= k[i];
            opad[i] ^= k[i];
        }
        let mut inner = Sha256::new();
        inner.update(&ipad);
        let mut outer = Sha256::new();
        outer.update(&opad);
        Self { inner, outer }
    }

    #[inline]
    fn digest(&self, data: &[u8]) -> [u8; 32] {
        let mut inner = self.inner.clone();
        inner.update(data);
        let ih = inner.finish();
        let mut outer = self.outer.clone();
        outer.update(&ih);
        outer.finish()
    }
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    HmacSha256::new(key).digest(data)
}

pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    hmac_sha256(salt, ikm)
}

pub fn hkdf_expand(prk: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    if len == 0 {
        return out;
    }
    let hmac = HmacSha256::new(prk);
    // Single reusable input: [T (32) | info | counter].
    let mut data = vec![0u8; 33 + info.len()];
    data[32..32 + info.len()].copy_from_slice(info);
    let counter_at = 32 + info.len();
    let mut counter = 1u8;
    loop {
        data[counter_at] = counter;
        // The first block has no preceding T; later blocks reuse the slot.
        let t = if out.is_empty() { hmac.digest(&data[32..]) } else { hmac.digest(&data) };
        out.extend_from_slice(&t);
        if out.len() >= len {
            break;
        }
        data[..32].copy_from_slice(&t);
        counter = counter.wrapping_add(1);
    }
    out.truncate(len);
    out
}

fn expand_label_prefixed(secret: &[u8], prefix: &str, label: &str, context: &[u8], len: usize) -> Vec<u8> {
    let full = format!("{prefix}{label}");
    let mut info = Vec::with_capacity(6 + full.len() + context.len());
    info.extend_from_slice(&(len as u16).to_be_bytes());
    info.push(full.len() as u8);
    info.extend_from_slice(full.as_bytes());
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    hkdf_expand(secret, &info, len)
}

/// RFC 8446 §7.1: HKDF-Expand-Label with the `tls13 ` prefix.
///
/// RFC 9001 §5.1 uses this exact function for QUIC too: the label itself
/// carries the `quic ` word (e.g. `quic key`) while the HkdfLabel prefix
/// stays `tls13 `.
pub fn hkdf_expand_label(secret: &[u8], label: &str, context: &[u8], len: usize) -> Vec<u8> {
    expand_label_prefixed(secret, "tls13 ", label, context, len)
}

/// HKDF-Expand-Label with the `quic ` prefix (e.g. label `key` becomes
/// `quic key`). Use this when a caller wants the prefix itself to select
/// the QUIC key space; RFC 9001 instead spells the full label as
/// `quic key` with the `tls13 ` prefix, which `hkdf_expand_label` covers.
pub fn hkdf_expand_label_quic(secret: &[u8], label: &str, context: &[u8], len: usize) -> Vec<u8> {
    expand_label_prefixed(secret, "quic ", label, context, len)
}

pub fn derive_secret(secret: &[u8], label: &str, transcript_hash: &[u8]) -> Vec<u8> {
    hkdf_expand_label(secret, label, transcript_hash, 32)
}

pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    if len == 0 {
        return out;
    }
    let hmac = HmacSha256::new(password);
    // Single reusable input: [salt | block index], only the index changes.
    let mut data = Vec::with_capacity(salt.len() + 4);
    data.extend_from_slice(salt);
    data.extend_from_slice(&[0u8; 4]);
    let index_at = salt.len();
    let blocks = (len + 31) / 32;
    for i in 1..=blocks {
        data[index_at..].copy_from_slice(&(i as u32).to_be_bytes());
        let mut t = hmac.digest(&data);
        let mut u = t;
        for _ in 1..iterations {
            u = hmac.digest(&u);
            for j in 0..32 {
                t[j] ^= u[j];
            }
        }
        out.extend_from_slice(&t);
    }
    out.truncate(len);
    out
}

/// Runtime-dispatched constant-time comparison (AVX2 / SSE2 / scalar).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    crate::simd::constant_time_eq(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sha256::hex;

    #[test]
    fn hmac_vector() {
        assert_eq!(
            hex(&hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog")),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn hmac_long_key_and_reuse() {
        let long_key = [0xabu8; 130];
        let hashed_key = sha256(&long_key);
        // A key longer than the block size must be hashed down to 32 bytes.
        assert_eq!(hex(&hmac_sha256(&long_key, b"payload")), hex(&hmac_sha256(&hashed_key, b"payload")));
        // Same context, two messages: no state leakage between digests.
        let ctx = HmacSha256::new(b"reusable");
        assert_eq!(ctx.digest(b"one"), hmac_sha256(b"reusable", b"one"));
        assert_eq!(ctx.digest(b"two"), hmac_sha256(b"reusable", b"two"));
        assert_eq!(ctx.digest(b"one"), hmac_sha256(b"reusable", b"one"));
    }

    #[test]
    fn hkdf_vector() {
        // RFC 5869 test case 1
        let ikm = [0x0b; 22];
        let salt = [0x00,0x01,0x02,0x03,0x04,0x05,0x06,0x07,0x08,0x09,0x0a,0x0b,0x0c];
        let info = [0xf0,0xf1,0xf2,0xf3,0xf4,0xf5,0xf6,0xf7,0xf8,0xf9];
        let prk = hkdf_extract(&salt, &ikm);
        assert_eq!(hex(&prk), "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5");
        assert_eq!(hex(&hkdf_expand(&prk, &info, 42)),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865");
    }

    #[test]
    fn hkdf_expand_lengths_and_reuse() {
        let prk = [0x42u8; 32];
        let info = b"context";
        let full = hkdf_expand(&prk, info, 96);
        assert_eq!(full.len(), 96);
        // Independent runs must not share buffer state.
        assert_eq!(hkdf_expand(&prk, info, 96), full);
        assert_eq!(hkdf_expand(&prk, info, 0), Vec::<u8>::new());
        assert_eq!(hkdf_expand(&prk, info, 1), full[..1]);
        assert_eq!(hkdf_expand(&prk, info, 33), full[..33]);
        // Counter/prefix bytes belong to each block, not to the next call.
        assert_eq!(&full[32..64], &hkdf_expand(&prk, info, 64)[32..64]);
        assert_eq!(hex(&hkdf_expand_label(&prk, "key", b"", 16)), hex(&hkdf_expand(&prk, &{
            let mut v = Vec::new();
            v.extend_from_slice(&16u16.to_be_bytes());
            v.push(b"tls13 key".len() as u8);
            v.extend_from_slice(b"tls13 key");
            v.push(0);
            v
        }, 16)));
    }

    #[test]
    fn quic_label_prefixes() {
        // RFC 9001 Appendix A.1: HkdfLabel for "quic key" with the TLS prefix.
        let rfc = hkdf_expand_label(&[0x42; 32], "quic key", b"", 16);
        let mut info = vec![0, 16, 14];
        info.extend_from_slice(b"tls13 quic key");
        info.push(0);
        assert_eq!(rfc, hkdf_expand(&[0x42; 32], &info, 16));
        // The `quic ` prefix helper has its own, distinct key space.
        let prefixed = hkdf_expand_label_quic(&[0x42; 32], "key", b"", 16);
        assert_ne!(rfc, prefixed);
        let mut quic_info = vec![0, 16, 8];
        quic_info.extend_from_slice(b"quic key");
        quic_info.push(0);
        assert_eq!(prefixed, hkdf_expand(&[0x42; 32], &quic_info, 16));
    }

    #[test]
    fn pbkdf2_vector() {
        assert_eq!(hex(&pbkdf2_sha256(b"password", b"salt", 1, 32)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");
    }

    #[test]
    fn pbkdf2_multiple_iterations_and_blocks() {
        // RFC 6070 vectors for PBKDF2-HMAC-SHA256.
        assert_eq!(hex(&pbkdf2_sha256(b"password", b"salt", 2, 32)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43");
        assert_eq!(hex(&pbkdf2_sha256(b"password", b"salt", 4096, 32)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a");
        // Multiple blocks and a partial final block.
        let full = pbkdf2_sha256(b"password", b"salt", 2, 64);
        assert_eq!(&full[..32], &pbkdf2_sha256(b"password", b"salt", 2, 32)[..]);
        assert_eq!(pbkdf2_sha256(b"password", b"salt", 2, 40), full[..40]);
        assert_eq!(pbkdf2_sha256(b"password", b"salt", 2, 0), Vec::<u8>::new());
    }

    #[test]
    fn constant_time_eq_cases() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(constant_time_eq(b"", b""));
    }
}
