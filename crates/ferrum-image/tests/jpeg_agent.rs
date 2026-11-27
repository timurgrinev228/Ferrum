use ferrum_image::{decode_jpeg, ImageError};
use std::collections::HashSet;

const SMALL: &[u8] = include_bytes!("data/test.jpg");
const BIG: &[u8] = include_bytes!("data/big.jpg");

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.push(0xff);
    out.push(marker);
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

fn dht(spec: u8, counts: &[u8; 16], symbols: &[u8]) -> Vec<u8> {
    let mut body = vec![spec];
    body.extend_from_slice(counts);
    body.extend_from_slice(symbols);
    body
}

/// Header of a 1-component baseline JPEG with a one-bit DC=0 table and a
/// one-bit EOB table. The caller appends entropy bytes and EOI.
fn header(
    width: u16, height: u16, restart: Option<u16>,
    dc_counts: &[u8; 16], dc_symbols: &[u8],
    ac_counts: &[u8; 16], ac_symbols: &[u8],
) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];

    let mut dqt = vec![0u8; 65];
    dqt[1..].fill(16);
    segment(&mut out, 0xdb, &dqt);

    let sof = [
        8,
        (height >> 8) as u8, height as u8,
        (width >> 8) as u8, width as u8,
        1, 1, 0x11, 0,
    ];
    segment(&mut out, 0xc0, &sof);

    segment(&mut out, 0xc4, &dht(0x00, dc_counts, dc_symbols));
    segment(&mut out, 0xc4, &dht(0x10, ac_counts, ac_symbols));

    if let Some(interval) = restart {
        segment(&mut out, 0xdd, &interval.to_be_bytes());
    }

    segment(&mut out, 0xda, &[1, 1, 0x00, 0, 63, 0]);
    out
}

fn valid_counts() -> [u8; 16] {
    let mut counts = [0u8; 16];
    counts[0] = 1;
    counts
}

fn valid_stream(width: u16, height: u16, restart: Option<u16>) -> Vec<u8> {
    let counts = valid_counts();
    let mut out = header(width, height, restart, &counts, &[0], &counts, &[0]);
    out.extend_from_slice(&[0x3f, 0xff, 0xd9]);
    out
}

#[test]
fn baseline_fixtures_decode_with_expected_pixels() {
    let small = decode_jpeg(SMALL).unwrap();
    assert_eq!((small.width, small.height), (4, 4));
    assert!(small.get(2, 2)[0] > 200, "unexpected red channel");
    assert!(small.get(2, 2)[2] < 80, "unexpected blue channel");

    let big = decode_jpeg(BIG).unwrap();
    assert_eq!((big.width, big.height), (32, 24));
    let mut colors = HashSet::new();
    for y in 0..big.height {
        for x in 0..big.width {
            colors.insert(big.get(x, y));
        }
    }
    assert!(colors.len() > 32, "upsampling lost detail: {} colors", colors.len());
    assert!(big.get(0, 0)[0] < 80, "bad gradient start");
    assert!(big.get(31, 23)[0] > 100, "bad gradient end");
}

#[test]
fn handcrafted_dc_only_stream_decodes_as_flat_gray() {
    let img = decode_jpeg(&valid_stream(1, 1, None)).unwrap();
    assert_eq!((img.width, img.height), (1, 1));
    assert_eq!(img.get(0, 0), [128, 128, 128, 255]);
}

#[test]
fn truncation_never_panics() {
    for data in [SMALL, BIG] {
        for end in 0..=data.len() {
            let _ = decode_jpeg(&data[..end]);
        }
    }
    // Deterministic garbage with a valid SOI to exercise the marker parser.
    let mut state = 0x1234_5678u32;
    for _ in 0..1024 {
        let mut data = vec![0xff, 0xd8];
        for _ in 0..64 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            data.push((state >> 16) as u8);
        }
        let _ = decode_jpeg(&data);
    }
}

#[test]
fn malformed_tables_and_headers_are_rejected() {
    let counts = valid_counts();

    let overfull = [3u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut data = header(1, 1, None, &overfull, &[0, 0, 0], &counts, &[0]);
    data.extend_from_slice(&[0x3f, 0xff, 0xd9]);
    assert!(matches!(decode_jpeg(&data), Err(ImageError::Parse(_))));

    let mut data = header(1, 1, None, &counts, &[], &counts, &[0]);
    data.extend_from_slice(&[0x3f, 0xff, 0xd9]);
    assert!(decode_jpeg(&data).is_err());

    let mut data = header(1, 1, None, &counts, &[17], &counts, &[0]);
    data.extend_from_slice(&[0x3f, 0xff, 0xd9]);
    assert!(matches!(decode_jpeg(&data), Err(ImageError::Parse(_))));

    let mut data = header(1, 1, None, &counts, &[0], &counts, &[0]);
    let sof = data.iter().position(|&b| b == 0xc0).unwrap();
    data[sof + 2 + 8] = 4; // quant table id out of range
    assert!(decode_jpeg(&data).is_err());

    let mut data = header(1, 1, None, &counts, &[0], &counts, &[0]);
    let sof = data.iter().position(|&b| b == 0xc0).unwrap();
    data[sof + 2 + 7] = 0; // zero sampling factor
    assert!(decode_jpeg(&data).is_err());
}

#[test]
fn restart_markers_are_honoured() {
    let mut data = header(16, 1, Some(1), &valid_counts(), &[0], &valid_counts(), &[0]);
    data.extend_from_slice(&[0x3f, 0xff, 0xd0, 0x3f, 0xff, 0xd9]);
    let img = decode_jpeg(&data).unwrap();
    assert_eq!((img.width, img.height), (16, 1));
    assert_eq!(img.get(15, 0), [128, 128, 128, 255]);

    let mut data = header(16, 1, Some(1), &valid_counts(), &[0], &valid_counts(), &[0]);
    data.extend_from_slice(&[0x3f, 0x3f, 0xff, 0xd9]); // restart marker missing
    assert!(decode_jpeg(&data).is_err());

    let mut data = header(16, 1, Some(1), &valid_counts(), &[0], &valid_counts(), &[0]);
    data.extend_from_slice(&[0x3f, 0xff, 0xd1, 0x3f, 0xff, 0xd9]); // wrong marker
    assert!(decode_jpeg(&data).is_err());
}

#[test]
fn repeated_decode_is_fast_and_stable() {
    let started = std::time::Instant::now();
    let mut last = None;
    for _ in 0..500 {
        last = Some(decode_jpeg(BIG).unwrap());
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "decode regressed");
    let img = last.unwrap();
    assert_eq!(img.get(0, 0), [26, 0, 7, 255]);
}
