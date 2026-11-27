//! Section J: APNG animation, ICC/EXIF metadata, WebP sniffing, fuzz corpus.

use ferrum_compress::{crc32, zlib_compress};
use ferrum_image::{
    Image, ImageError, Metadata, apply_orientation, decode, decode_animation, parse_metadata,
};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn chunk(out: &mut Vec<u8>, typ: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(&out[start..]).to_be_bytes());
}

fn raw_rgba(rows: &[[[u8; 4]; 2]]) -> Vec<u8> {
    let mut raw = Vec::new();
    for row in rows {
        raw.push(0);
        for p in row { raw.extend_from_slice(p); }
    }
    raw
}

fn fctl(seq: u32, w: u32, h: u32, x: u32, y: u32, dispose: u8, blend: u8) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&seq.to_be_bytes());
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&x.to_be_bytes());
    b.extend_from_slice(&(10u16).to_be_bytes()); // delay den
    b.extend_from_slice(&(1u16).to_be_bytes());  // delay num -> 100 ms
    b.extend_from_slice(&y.to_be_bytes());
    b.push(dispose);
    b.push(blend);
    b
}

fn apng() -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    let mut actl = Vec::new();
    actl.extend_from_slice(&2u32.to_be_bytes());
    actl.extend_from_slice(&0u16.to_be_bytes());
    chunk(&mut out, b"acTL", &actl);
    chunk(&mut out, b"fcTL", &fctl(0, 2, 2, 0, 0, 0, 0));
    let frame0 = raw_rgba(&[
        [[255, 0, 0, 255], [0, 255, 0, 255]],
        [[0, 0, 255, 255], [255, 255, 0, 255]],
    ]);
    chunk(&mut out, b"IDAT", &zlib_compress(&frame0));
    chunk(&mut out, b"fcTL", &fctl(1, 2, 2, 0, 0, 0, 0));
    let mut fdat = 2u32.to_be_bytes().to_vec();
    let frame1 = raw_rgba(&[
        [[1, 2, 3, 255], [4, 5, 6, 255]],
        [[7, 8, 9, 255], [10, 11, 12, 255]],
    ]);
    fdat.extend_from_slice(&zlib_compress(&frame1));
    chunk(&mut out, b"fdAT", &fdat);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[test]
fn apng_two_frames_and_delays() {
    let bytes = apng();
    let anim = decode_animation(&bytes).unwrap();
    assert_eq!((anim.width, anim.height), (2, 2));
    assert_eq!(anim.frames.len(), 2);
    assert!(anim.frames.iter().all(|f| f.delay_ms == 100));
    assert_eq!(anim.frames[0].image.get(0, 0), [255, 0, 0, 255]);
    assert_eq!(anim.frames[1].image.get(1, 1), [10, 11, 12, 255]);
    // Plain decode keeps working on APNG containers.
    assert_eq!(decode(&bytes).unwrap().get(0, 0), [255, 0, 0, 255]);
}

#[test]
fn apng_rejects_broken_sequence_and_counts() {
    let mut bytes = apng();
    // Break the fdAT sequence number; frame count then mismatches too.
    let at = bytes.windows(4).position(|w| w == [0, 0, 0, 1]).unwrap();
    bytes[at + 3] = 9;
    assert!(decode_animation(&bytes).is_err());
    assert!(decode_animation(b"not a png").is_err());
}

#[test]
fn apng_fuzz_never_panics() {
    let seed = apng();
    for len in 0..=seed.len() {
        let r = catch_unwind(AssertUnwindSafe(|| decode_animation(&seed[..len])));
        assert!(r.is_ok(), "APNG truncation at {len} panicked");
    }
    let mut state = 0x1234_5678u64;
    for case in 0..300 {
        let mut bytes = seed.clone();
        for _ in 0..3 {
            state ^= state << 13; state ^= state >> 7; state ^= state << 17;
            let i = (state as usize) % bytes.len();
            bytes[i] ^= (state >> 24) as u8;
        }
        let r = catch_unwind(AssertUnwindSafe(|| decode_animation(&bytes)));
        assert!(r.is_ok(), "APNG fuzz case {case} panicked");
    }
}

#[test]
fn png_icc_and_exif_orientation() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    let mut iccp = b"sRGB\0".to_vec();
    iccp.push(0);
    iccp.extend_from_slice(&zlib_compress(b"fake icc profile"));
    chunk(&mut png, b"iCCP", &iccp);
    // TIFF: II, 42, IFD at 8, Orientation = 6.
    let tiff = [
        b'I', b'I', 42, 0, 8, 0, 0, 0,
        1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0,
        0, 0, 0, 0,
    ];
    chunk(&mut png, b"eXIf", &tiff);
    chunk(&mut png, b"IDAT", &zlib_compress(&[0, 10, 20, 30, 40, 50, 60]));
    chunk(&mut png, b"IEND", &[]);

    let meta = parse_metadata(&png);
    assert_eq!(meta.orientation, 6);
    assert_eq!(meta.icc_profile.as_deref(), Some(&b"fake icc profile"[..]));
    assert!(meta.is_oriented());

    let mut img = Image::new(2, 1);
    img.set(0, 0, [1, 2, 3, 255]);
    img.set(1, 0, [4, 5, 6, 255]);
    let turned = apply_orientation(&img, meta.orientation);
    assert_eq!((turned.width, turned.height), (1, 2));
    assert_eq!(turned.get(0, 0), img.get(0, 0));
}

#[test]
fn webp_reports_precise_unsupported() {
    let mut webp = b"RIFF".to_vec();
    webp.extend_from_slice(&20u32.to_le_bytes());
    webp.extend_from_slice(b"WEBPVP8L");
    webp.extend_from_slice(&8u32.to_le_bytes());
    webp.extend_from_slice(&[0u8; 8]);
    match decode(&webp) {
        Err(ImageError::Unsupported(msg)) => assert!(msg.contains("VP8L"), "{msg}"),
        other => panic!("expected VP8L unsupported, got {other:?}"),
    }
    let empty: Metadata = parse_metadata(&webp);
    assert!(!empty.is_oriented());
}
