use ferrum_compress::{
    adler32, crc32, deflate_stored, gunzip, gzip_compress, inflate, unzlib, zlib_compress,
};

fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect()
}

fn corpus() -> Vec<(&'static str, Vec<u8>)> {
    let mut items: Vec<(&'static str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("one byte", vec![0x41]),
        ("single zero", vec![0x00]),
        ("all bytes", (0..=255u8).collect()),
        ("repeat A", vec![b'A'; 4096]),
        ("repeat nul", vec![0; 1024]),
        ("alternating", b"ab".repeat(2048)),
        ("periodic", b"ferrum-compress ".repeat(512)),
        ("unicode cyrillic", "Привет, мир! Ёжик в тумане. ".repeat(64).into_bytes()),
        ("unicode mixed", "🦀 fern 🌍 — ñ, ü, 日本, ελληνικά\n".repeat(48).into_bytes()),
        ("random small", pseudo_random(257, 0x1234_5678)),
        ("random medium", pseudo_random(8192, 0xdead_beef)),
        ("random block minus one", pseudo_random(65_534, 7)),
        ("random block exact", pseudo_random(65_535, 8)),
        ("random block plus one", pseudo_random(65_536, 9)),
        ("multi block", pseudo_random(2 * 65_535 + 1, 42)),
        ("large mixed", {
            let mut data = pseudo_random(3 * 65_535 + 123, 99);
            for chunk in data.chunks_mut(997) {
                chunk.fill(b'Z');
            }
            data
        }),
    ];
    items.push(("repeat long", b"x".repeat(200_000)));
    items
}

fn assert_gzip(label: &str, data: &[u8]) {
    let encoded = gzip_compress(data);
    assert_eq!(&encoded[..4], &[0x1f, 0x8b, 8, 0], "gzip header: {label}");
    assert_eq!(&encoded[4..10], &[0, 0, 0, 0, 0, 3], "gzip fixed header fields: {label}");
    assert_eq!(&encoded[10..10 + deflate_stored(data).len()], &deflate_stored(data)[..], "gzip payload: {label}");
    let tail = &encoded[encoded.len() - 8..];
    assert_eq!(&tail[..4], &crc32(data).to_le_bytes(), "gzip crc32: {label}");
    assert_eq!(&tail[4..], &(data.len() as u32).to_le_bytes(), "gzip isize: {label}");
    assert_eq!(gunzip(&encoded).expect("gunzip failed"), data, "gzip round-trip: {label}");
}

fn assert_zlib(label: &str, data: &[u8]) {
    let encoded = zlib_compress(data);
    assert_eq!(&encoded[..2], &[0x78, 0x01], "zlib header: {label}");
    assert_eq!(&encoded[2..2 + deflate_stored(data).len()], &deflate_stored(data)[..], "zlib payload: {label}");
    assert_eq!(&encoded[encoded.len() - 4..], &adler32(data).to_be_bytes(), "zlib adler32: {label}");
    assert_eq!(unzlib(&encoded).expect("unzlib failed"), data, "zlib round-trip: {label}");
}

fn assert_deflate(label: &str, data: &[u8]) {
    let encoded = deflate_stored(data);
    let first_len = data.len().min(65_535);
    assert_eq!(encoded[0] & 0x06, 0, "deflate BTYPE must be stored: {label}");
    assert_eq!(encoded[0] & 1, (first_len == data.len()) as u8, "deflate BFINAL: {label}");
    assert_eq!(&encoded[1..3], &(first_len as u16).to_le_bytes(), "deflate LEN: {label}");
    assert_eq!(&encoded[3..5], &(!(first_len as u16)).to_le_bytes(), "deflate NLEN: {label}");
    assert_eq!(inflate(&encoded).expect("inflate failed"), data, "deflate round-trip: {label}");
}

fn roundtrip_all(label: &str, data: &[u8]) {
    assert_gzip(label, data);
    assert_zlib(label, data);
    assert_deflate(label, data);
}

#[test]
fn roundtrip_corpus_gzip_zlib_deflate() {
    for (label, data) in corpus() {
        roundtrip_all(label, &data);
    }
}

#[test]
fn roundtrip_empty_payloads() {
    let empty: [u8; 0] = [];
    roundtrip_all("empty slice", &empty);
    roundtrip_all("empty vec", &Vec::<u8>::new());
    assert_eq!(deflate_stored(&empty), vec![1, 0, 0, 255, 255]);
    assert_eq!(inflate(&deflate_stored(&empty)).unwrap(), empty);
}

#[test]
fn roundtrip_repeats_and_unicode() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("A x100000", vec![b'A'; 100_000]),
        ("zero x70000", vec![0; 70_000]),
        ("cyrillic", "Привет, мир!".repeat(3000).into_bytes()),
        ("emoji", "🦀🌍".repeat(9000).into_bytes()),
        ("mixed scripts", "日本語 ελληνικा עברית العربية".repeat(2000).into_bytes()),
    ];
    for (label, data) in cases {
        roundtrip_all(label, &data);
    }
}

#[test]
fn roundtrip_random_lengths() {
    for len in [1usize, 2, 3, 7, 31, 255, 256, 257, 1023, 4096, 65_534, 65_535, 65_536, 131_071] {
        let data = pseudo_random(len, len as u64 ^ 0xa5a5_a5a5);
        roundtrip_all(&format!("random len {len}"), &data);
    }
}

#[test]
fn roundtrip_large_multi_block() {
    for len in [131_070usize, 131_071, 196_605, 300_001] {
        let mut data = pseudo_random(len, len as u64);
        data[65_535] ^= 0xff;
        data[131_070.min(len - 1)] ^= 0xff;
        roundtrip_all(&format!("large len {len}"), &data);
    }
}

#[test]
fn checksum_reference_vectors() {
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    assert_eq!(crc32(b""), 0);
    assert_eq!(adler32(b""), 1);
}
