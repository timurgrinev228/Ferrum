//! Runtime-dispatched SIMD helpers.
//!
//! No intrinsic is ever called unless the CPU feature was detected at
//! runtime. x86/x86_64 get an AVX2 path and an SSE2 path; every other
//! target (and any CPU without those features) uses the scalar path.
//! This keeps the crate free of unconditional `x86_64` intrinsics, which
//! would raise SIGILL on older CPUs and would not compile on ARM at all.

/// Constant-time byte-string equality.
///
/// The only branches depend on the *lengths*, never on the contents.
/// Returns `false` immediately when the lengths differ; equal-length
/// comparisons always scan every byte.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: the feature check above guarantees AVX2 is available.
            return unsafe { avx2_eq(a, b) };
        }
        if std::is_x86_feature_detected!("sse2") {
            // SAFETY: the feature check above guarantees SSE2 is available.
            return unsafe { sse2_eq(a, b) };
        }
    }
    scalar_eq(a, b)
}

#[inline]
fn scalar_eq(a: &[u8], b: &[u8]) -> bool {
    let mut acc = 0u8;
    for i in 0..a.len() {
        acc |= a[i] ^ b[i];
    }
    acc == 0
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn avx2_eq(a: &[u8], b: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64 as arch;
    #[cfg(target_arch = "x86")]
    use std::arch::x86 as arch;
    use arch::{
        _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8,
        _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8,
    };
    let mut acc = 0u32;
    let mut i = 0usize;
    while i + 32 <= a.len() {
        // SAFETY: the loop bounds guarantee 32 readable bytes in both slices.
        let x = _mm256_loadu_si256(a.as_ptr().add(i).cast());
        let y = _mm256_loadu_si256(b.as_ptr().add(i).cast());
        acc |= !_mm256_movemask_epi8(_mm256_cmpeq_epi8(x, y)) as u32;
        i += 32;
    }
    while i + 16 <= a.len() {
        // SAFETY: the loop bounds guarantee 16 readable bytes in both slices.
        let x = _mm_loadu_si128(a.as_ptr().add(i).cast());
        let y = _mm_loadu_si128(b.as_ptr().add(i).cast());
        acc |= (!_mm_movemask_epi8(_mm_cmpeq_epi8(x, y)) as u32) & 0xffff;
        i += 16;
    }
    for j in i..a.len() {
        acc |= (a[j] ^ b[j]) as u32;
    }
    acc == 0
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse2")]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn sse2_eq(a: &[u8], b: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64 as arch;
    #[cfg(target_arch = "x86")]
    use std::arch::x86 as arch;
    use arch::{_mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8};
    let mut acc = 0u32;
    let mut i = 0usize;
    while i + 16 <= a.len() {
        // SAFETY: the loop bounds guarantee 16 readable bytes in both slices.
        let x = _mm_loadu_si128(a.as_ptr().add(i).cast());
        let y = _mm_loadu_si128(b.as_ptr().add(i).cast());
        acc |= (!_mm_movemask_epi8(_mm_cmpeq_epi8(x, y)) as u32) & 0xffff;
        i += 16;
    }
    for j in i..a.len() {
        acc |= (a[j] ^ b[j]) as u32;
    }
    acc == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_matches_scalar() {
        let mut a = vec![0u8; 97];
        let mut b = a.clone();
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 64, 96, 97] {
            let (x, y) = (&a[..len], &b[..len]);
            assert_eq!(scalar_eq(x, y), constant_time_eq(x, y), "len {len}");
            if len > 0 {
                let mut changed = b.clone();
                changed[len - 1] ^= 1;
                assert_eq!(scalar_eq(x, &changed[..len]), constant_time_eq(x, &changed[..len]), "len {len}");
            }
        }
        for i in 0..a.len() {
            a[i] = (i as u8).wrapping_mul(7);
            b[i] = a[i];
        }
        assert!(constant_time_eq(&a, &b));
        b[63] ^= 0x80;
        assert!(!constant_time_eq(&a, &b));
        assert!(!constant_time_eq(&a[..4], &a[..5]));
    }
}
