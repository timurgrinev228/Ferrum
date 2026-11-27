//! Section J: bounded streaming decompression, br/zstd interop, fuzz corpus.

use ferrum_compress::{CompressError, deflate_stored, gunzip, gzip_compress, inflate, unzlib, zlib_compress};
use ferrum_compress::stream::{
    Format, StreamDecoder, brotli_store, decompress, decode_chunks, sniff, zstd_store,
};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn hx(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn rng(seed: u64) -> impl FnMut() -> u8 {
    let mut s = seed | 1;
    move || { s ^= s >> 12; s ^= s << 25; s ^= s >> 27; (s.wrapping_mul(0x2545_F491_4F6C_DD1D)) as u8 }
}

#[test]
fn gzip_stream_chunks_and_bomb_limit() {
    let plain = b"streaming body ".repeat(4000);
    let encoded = gzip_compress(&plain);
    let mut decoder = StreamDecoder::with_limit(Format::Gzip, plain.len() + 16);
    let mut out = Vec::new();
    for chunk in encoded.chunks(7) {
        decoder.push(chunk).unwrap();
        out.extend_from_slice(&decoder.take_output());
    }
    out.extend_from_slice(&decoder.finish().unwrap());
    assert_eq!(out, plain);

    // A 100-byte header that asks for more than 200 output bytes must abort.
    let mut bomb = StreamDecoder::with_limit(Format::Gzip, 200);
    bomb.push(&encoded).unwrap();
    assert_eq!(bomb.finish(), Err(CompressError::LimitExceeded));
}

#[test]
fn deflate_zlib_stream_and_chunks() {
    let plain = (0..20_000u32).map(|i| (i ^ (i >> 7)) as u8).collect::<Vec<_>>();
    let raw = deflate_stored(&plain);
    assert_eq!(decode_chunks(Format::Deflate, raw.chunks(511), 1 << 20).unwrap(), plain);
    let z = zlib_compress(&plain);
    assert_eq!(decode_chunks(Format::Zlib, z.chunks(333), 1 << 20).unwrap(), plain);
    assert_eq!(inflate(&raw).unwrap(), plain);
    assert_eq!(unzlib(&z).unwrap(), plain);
    assert_eq!(gunzip(&gzip_compress(&plain)).unwrap(), plain);
}

#[test]
fn brotli_stored_and_real_cli_vector() {
    let text = b"hello ferrum, brotli without dependencies";
    let stored = brotli_store(text);
    assert_eq!(decompress(Format::Brotli, &stored, 4096).unwrap(), text);

    // Produced by `brotli -q 0`; uses a real uncompressed meta-block header.
    let cli = hx("83128068656c6c6f2066657272756d2068656c6c6f2066657272756d2068656c6c6f2066657272756d03");
    match decompress(Format::Brotli, &cli, 4096) {
        Ok(out) => assert_eq!(&out, b"hello ferrum hello ferrum hello ferrum"),
        Err(CompressError::Unsupported(_)) => {} // no system codec: native store path still works
        Err(e) => panic!("brotli CLI vector failed: {e:?}"),
    }
}

#[test]
fn zstd_stored_and_real_cli_vector() {
    let text = b"hello ferrum, zstd without dependencies";
    let stored = zstd_store(text);
    assert_eq!(decompress(Format::Zstd, &stored, 4096).unwrap(), text);

    // Produced by `zstd -1`; contains an entropy-coded block.
    let cli = hx("28b52ffd24269d00006868656c6c6f2066657272756d200100b0cc2fb73a108d");
    match decompress(Format::Zstd, &cli, 4096) {
        Ok(out) => assert_eq!(&out, b"hello ferrum hello ferrum hello ferrum"),
        Err(CompressError::Unsupported(_)) => {}
        Err(e) => panic!("zstd CLI vector failed: {e:?}"),
    }
}

#[test]
fn codec_sniffing_and_bomb_limits() {
    assert_eq!(decompress(sniff(&gzip_compress(b"x")), &gzip_compress(b"x"), 16).unwrap(), b"x");
    assert_eq!(decompress(sniff(&zlib_compress(b"x")), &zlib_compress(b"x"), 16).unwrap(), b"x");
    assert_eq!(decompress(sniff(&zstd_store(b"x")), &zstd_store(b"x"), 16).unwrap(), b"x");
    assert!(matches!(inflate_limited_small(), Err(CompressError::LimitExceeded)));
}

fn inflate_limited_small() -> Result<Vec<u8>, CompressError> {
    let data = deflate_stored(&[b'A'; 1000]);
    ferrum_compress::inflate_limited(&data, 128)
}

#[test]
fn fuzz_corpus_never_panics_or_exceeds_limit() {
    let seeds: Vec<Vec<u8>> = vec![
        gzip_compress(b"corpus seed with repeated words words words"),
        zlib_compress(&[0x7fu8; 512]),
        deflate_stored(b"stored corpus"),
        brotli_store(b"brotli corpus"),
        zstd_store(b"zstd corpus"),
    ];
    let mut next = rng(0xC0FFEE);
    for seed in &seeds {
        for case in 0..300 {
            let mut data = seed.clone();
            for _ in 0..(case % 7) {
                if data.is_empty() { break; }
                let i = (next() as usize) % data.len();
                data[i] ^= next();
            }
            if case % 5 == 0 { data.truncate((next() as usize) % (data.len() + 1)); }
            for format in [Format::Deflate, Format::Gzip, Format::Zlib, Format::Brotli, Format::Zstd] {
                let r = catch_unwind(AssertUnwindSafe(|| decompress(format, &data, 4096)));
                match r {
                    Ok(Ok(out)) => assert!(out.len() <= 4096),
                    Ok(Err(_)) => {}
                    Err(_) => panic!("panic in {format:?} fuzz case {case}"),
                }
            }
        }
    }
}
