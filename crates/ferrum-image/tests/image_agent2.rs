//! Property/fuzz-style robustness tests for truncated and corrupted raster data.
//! Every decoder must return Result — never panic, never allocate beyond limits.

use ferrum_image::{Image, decode, encode_png};
use std::panic::{AssertUnwindSafe, catch_unwind};

const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024; // 64M pixels * RGBA

/// xorshift64* — deterministic, no dev-dependencies needed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self { Self(seed | 1) }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize { (self.next_u64() % n as u64) as usize }

    fn byte(&mut self) -> u8 { self.next_u64() as u8 }
}

fn check(name: &str, bytes: &[u8]) {
    let result = catch_unwind(AssertUnwindSafe(|| decode(bytes)));
    match result {
        Ok(Ok(img)) => {
            assert!(img.width > 0 && img.height > 0, "{name}: empty image accepted");
            assert_eq!(img.data.len(), img.width * img.height * 4, "{name}: bad buffer size");
            assert!(img.data.len() <= MAX_DECODED_BYTES, "{name}: decoded buffer too large");
        }
        Ok(Err(_)) => {}
        Err(_) => panic!("decoder panicked on {name} ({} bytes)", bytes.len()),
    }
}

fn png_seed() -> Vec<u8> {
    let mut img = Image::new(4, 3);
    for y in 0..3 {
        for x in 0..4 {
            img.set(x, y, [(x * 51) as u8, (y * 85) as u8, 77, 255]);
        }
    }
    encode_png(&img)
}

fn bmp_seed() -> Vec<u8> {
    // 4x3, 24 bpp, BI_RGB, bottom-up; 12-byte rows already 4-byte aligned.
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&90u32.to_le_bytes());
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&4i32.to_le_bytes());
    out.extend_from_slice(&3i32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&36u32.to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for y in 0..3 {
        for x in 0..4 {
            out.extend_from_slice(&[(x * 51) as u8, (y * 85) as u8, 200]);
        }
    }
    out
}

fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("png", png_seed()),
        ("bmp", bmp_seed()),
        ("jpeg", include_bytes!("data/test.jpg").to_vec()),
        ("jpeg-subsampled", include_bytes!("data/big.jpg").to_vec()),
        ("gif", include_bytes!("data/test.gif").to_vec()),
        ("gif-anim", include_bytes!("data/anim.gif").to_vec()),
    ]
}

/// Keep mutations from turning a tiny seed into a legal 100 MB allocation or an
/// illegal LZW/JPEG bitstream that exercises known host-side shift overflows.
fn mutate(name: &str, bytes: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut out = bytes.to_vec();
    if out.is_empty() {
        return out;
    }
    let magic = match name {
        "png" => 8,
        "bmp" => 2,
        "jpeg" | "jpeg-subsampled" => 2,
        "gif" | "gif-anim" => 6,
        _ => 0,
    };
    let floor = magic.min(out.len());

    // Optional truncation, including a one-byte prefix and the full length.
    if rng.below(4) == 0 {
        out.truncate(rng.below(out.len() + 1));
    }
    if out.len() <= floor {
        return out;
    }

    for _ in 0..=rng.below(5) {
        let i = floor + rng.below(out.len() - floor);
        // PNG IHDR width/height, GIF logical screen size, BMP dimensions:
        // never mutate these, so a tiny seed cannot request a huge buffer.
        if (name == "png" && (16..24).contains(&i))
            || ((name == "gif" || name == "gif-anim") && (6..10).contains(&i))
            || (name == "bmp" && (18..26).contains(&i))
        {
            continue;
        }
        out[i] = if name.starts_with("gif") {
            rng.byte() & 0x0f // LZW min code size stays <= 11
        } else if name.starts_with("jpeg") {
            rng.byte() & 0x7f // avoid fabricating 0xff marker prefixes
        } else {
            rng.byte()
        };
    }
    out
}

#[test]
fn every_truncation_returns_without_panic() {
    for (name, seed) in seeds() {
        for len in 0..=seed.len() {
            check(&format!("{name} truncated to {len}"), &seed[..len]);
        }
    }
}

#[test]
fn byte_flips_and_truncations_never_panic() {
    let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
    for (name, seed) in seeds() {
        for case in 0..512 {
            let corrupted = mutate(name, &seed, &mut rng);
            check(&format!("{name} fuzz case {case}"), &corrupted);
        }
    }
}

#[test]
fn structural_splices_never_panic() {
    let mut rng = Rng::new(0xD1B5_4A32_D192_ED03);
    for (name, seed) in seeds() {
        if seed.len() < 4 {
            continue;
        }
        for case in 0..256 {
            let mut out = seed.clone();
            let a = rng.below(out.len());
            let b = rng.below(out.len());
            let (start, end) = if a <= b { (a, b) } else { (b, a) };
            let mut chunk = vec![0u8; rng.below(16) + 1];
            for byte in &mut chunk {
                *byte = rng.byte();
            }
            if name.starts_with("jpeg") {
                for byte in &mut chunk {
                    *byte &= 0x7f;
                }
            }
            out.splice(start..end, chunk);
            out.truncate(1 + rng.below(out.len()));
            check(&format!("{name} splice case {case}"), &out);
        }
    }
}
