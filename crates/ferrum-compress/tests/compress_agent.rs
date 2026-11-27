//! RFC 1951/1950/1952 vectors and robustness checks for ferrum-compress.
//! Vectors were produced with zlib/gzip and verified against them.

use ferrum_compress::{
    adler32, crc32, deflate_stored, gunzip, gzip_compress, inflate, unzlib, zlib_compress,
    CompressError,
};

fn hx(s: &str) -> Vec<u8> {
    assert_eq!(s.len() % 2, 0);
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

const STORED: &str = "011900e6ff68656c6c6f2066657272756d2068656c6c6f2066657272756d";
const FIXED: &str = "0bc9c82c56c82c56485428492d2ed15308c1cf0700";
const DYNAMIC: &str = "0bc94855282ccd4cce56482aca2fcf5348cbaf50c82acd2d2856c82f4b2d5228c94855c849acaa5448c94fd7530819553c1a1aa3692389ca390500";
const WINDOW32K: &str = "edc18100000000c320cdf9935ce100550100000000000000000000000000000000000000000000000000000000000000741b";
const MULTIBLOCK: &str = "4acb2c2a2e5148cac94fce5648c3ce06000000ffff2b4e4dcecf4b5148cac94fce5628c6c50100";
const ZLIB_STORED: &str = "7801011900e6ff68656c6c6f2066657272756d2068656c6c6f2066657272756d7c8409ab";
const ZLIB_DYNAMIC: &str = "789c0bc94855282ccd4cce56482aca2fcf5348cbaf50c82acd2d2856c82f4b2d5228c94855c849acaa5448c94fd7530819553c1a1aa3692389ca39050047a5431c";
const GZIP_FIELDS: &str = "1f8b081e00000000000308004142040078797a7a66657272756d2e74787400636f6d6d656e742068657265002e044bafca2c50c8484d4c492d5248cb4ccd49295628492d2e5148c72e0e00c94fd6652f000000";

#[test]
fn rfc1951_stored_block() {
    assert_eq!(inflate(&hx(STORED)).unwrap(), b"hello ferrum hello ferrum");
}

#[test]
fn rfc1951_fixed_huffman() {
    let want = b"This is a test. This is a test. This is a test.";
    assert_eq!(inflate(&hx(FIXED)).unwrap(), want);
}

#[test]
fn rfc1951_dynamic_huffman() {
    let want = b"The quick brown fox jumps over the lazy dog. ".repeat(20);
    assert_eq!(inflate(&hx(DYNAMIC)).unwrap(), want);
}

#[test]
fn rfc1951_32k_window_backreference() {
    let want = vec![b'X'; 32_768 + 300];
    assert_eq!(inflate(&hx(WINDOW32K)).unwrap(), want);
}

#[test]
fn rfc1951_multiple_blocks_with_empty_stored() {
    let want = b"first block first block first blocksecond block second block second block";
    assert_eq!(inflate(&hx(MULTIBLOCK)).unwrap(), want);
}

#[test]
fn rfc1950_zlib_vectors() {
    assert_eq!(unzlib(&hx(ZLIB_STORED)).unwrap(), b"hello ferrum hello ferrum");
    let want = b"The quick brown fox jumps over the lazy dog. ".repeat(20);
    assert_eq!(unzlib(&hx(ZLIB_DYNAMIC)).unwrap(), want);
}

#[test]
fn rfc1952_gzip_header_fields() {
    let want = b"gzip header fields test gzip header fields test";
    assert_eq!(gunzip(&hx(GZIP_FIELDS)).unwrap(), want);
}

#[test]
fn checksums_match_rfc() {
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    assert_eq!(crc32(b""), 0);
    assert_eq!(adler32(b""), 1);
    let big: Vec<u8> = (0..70_000u32).map(|i| (i ^ (i >> 8)) as u8).collect();
    assert_eq!(crc32(&big), 0x5c39_86b0);
    assert_eq!(adler32(&big), 0x2e99_18c1);
}

#[test]
fn stored_blocks_cross_64k_boundary() {
    let data: Vec<u8> = (0..140_000u32).map(|i| (i ^ (i >> 8)) as u8).collect();
    let raw = deflate_stored(&data);
    assert_eq!(inflate(&raw).unwrap(), data);
    assert_eq!(unzlib(&zlib_compress(&data)).unwrap(), data);
    assert_eq!(gunzip(&gzip_compress(&data)).unwrap(), data);
    assert_eq!(inflate(&deflate_stored(b"")).unwrap(), b"");
}

#[test]
fn corrupt_inputs_return_errors_not_panics() {
    assert_eq!(inflate(&[]), Err(CompressError::Truncated));
    assert_eq!(inflate(&hx("ff")), Err(CompressError::BadBlock));
    assert_eq!(gunzip(b"not gzip data beyond eighteen bytes"), Err(CompressError::BadHeader));

    let mut z = gzip_compress(b"checksum corruption");
    let n = z.len();
    z[n - 8] ^= 0xff;
    assert_eq!(gunzip(&z), Err(CompressError::Checksum));

    let mut z = zlib_compress(b"checksum corruption");
    let n = z.len();
    z[n - 1] ^= 0xff;
    assert_eq!(unzlib(&z), Err(CompressError::Checksum));

    let dyn_raw = hx(DYNAMIC);
    for i in 0..dyn_raw.len() {
        let mut bad = dyn_raw.clone();
        bad[i] ^= 0x5a;
        let _ = inflate(&bad); // must never panic
        let _ = inflate(&dyn_raw[..i]); // truncated prefixes must never panic
    }
}
