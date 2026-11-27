use ferrum_image::{decode_bmp, decode_png, encode_png, Image, ImageError};

fn crc32(bytes: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in bytes {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &x in bytes {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// zlib stream of uncompressed DEFLATE blocks — no dependency on the
/// compressor implementation under test.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let chunks: Vec<&[u8]> = data.chunks(65535).collect();
    let mut out = vec![0x78, 0x01];
    for (i, chunk) in chunks.iter().enumerate() {
        let len = chunk.len() as u16;
        out.push(if i + 1 == chunks.len() { 1 } else { 0 });
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn chunk(out: &mut Vec<u8>, typ: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    let mut crc_input = typ.to_vec();
    crc_input.extend_from_slice(body);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn png(w: u32, h: u32, color: u8, extra: Vec<([u8; 4], Vec<u8>)>, raw: &[u8]) -> Vec<u8> {
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, color, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &ihdr);
    for (typ, body) in extra { chunk(&mut out, &typ, &body); }
    chunk(&mut out, b"IDAT", &zlib_stored(raw));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn filter(src: &[u8], prev: &[u8], bpp: usize, f: u8) -> Vec<u8> {
    (0..src.len()).map(|i| {
        let a = if i >= bpp { src[i - bpp] } else { 0 };
        let b = if prev.is_empty() { 0 } else { prev[i] };
        let c = if prev.is_empty() || i < bpp { 0 } else { prev[i - bpp] };
        let pred = match f {
            0 => 0,
            1 => a,
            2 => b,
            3 => ((a as u16 + b as u16) / 2) as u8,
            4 => {
                let p = a as i32 + b as i32 - c as i32;
                let pa = (p - a as i32).abs();
                let pb = (p - b as i32).abs();
                let pc = (p - c as i32).abs();
                if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c }
            }
            _ => unreachable!(),
        };
        src[i].wrapping_sub(pred)
    }).collect()
}

#[test]
fn all_png_filters_decode() {
    let rows: Vec<Vec<u8>> = (0..5u8).map(|r| {
        let base = 10 + r;
        vec![base, base + 10, base + 20, base + 30, base + 40, base + 50, base + 60, base + 70]
    }).collect();
    let mut raw = Vec::new();
    for (y, row) in rows.iter().enumerate() {
        let f = y as u8;
        raw.push(f);
        raw.extend_from_slice(&filter(row, if y == 0 { &[] } else { &rows[y - 1] }, 4, f));
    }
    let img = decode_png(&png(2, 5, 6, vec![], &raw)).unwrap();
    assert_eq!((img.width, img.height), (2, 5));
    for (y, row) in rows.iter().enumerate() {
        for x in 0..2 {
            let got = img.get(x, y);
            let want = [row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]];
            assert_eq!(got, want, "filter {y} pixel {x}");
        }
    }
}

#[test]
fn png_transparency_variants() {
    let pal = decode_png(&png(2, 1, 3, vec![
        (*b"PLTE", vec![255, 0, 0, 0, 255, 0]),
        (*b"tRNS", vec![255, 0]),
    ], &[0, 0, 1])).unwrap();
    assert_eq!(pal.get(0, 0), [255, 0, 0, 255]);
    assert_eq!(pal.get(1, 0), [0, 255, 0, 0]);

    let gray = decode_png(&png(2, 1, 0, vec![(*b"tRNS", vec![0, 7])], &[0, 7, 9])).unwrap();
    assert_eq!(gray.get(0, 0), [7, 7, 7, 0]);
    assert_eq!(gray.get(1, 0), [9, 9, 9, 255]);

    let rgb = decode_png(&png(2, 1, 2, vec![(*b"tRNS", vec![0, 10, 0, 20, 0, 30])],
        &[0, 10, 20, 30, 1, 2, 3])).unwrap();
    assert_eq!(rgb.get(0, 0), [10, 20, 30, 0]);
    assert_eq!(rgb.get(1, 0), [1, 2, 3, 255]);
}

#[test]
fn png_rejects_hostile_headers() {
    let huge = png(0x0001_0000, 1, 6, vec![], &[0, 0, 0, 0, 0]);
    assert!(matches!(decode_png(&huge), Err(ImageError::Unsupported(_))));

    let mut bad_crc = png(1, 1, 6, vec![], &[0, 1, 2, 3, 255]);
    let i = bad_crc.len() - 1;
    bad_crc[i] ^= 0xff;
    assert!(matches!(decode_png(&bad_crc), Err(ImageError::Checksum)));

    let truncated = png(1, 1, 6, vec![], &[0, 1, 2, 3, 255]);
    assert!(decode_png(&truncated[..truncated.len() - 2]).is_err());

    let bad_filter = png(1, 1, 6, vec![], &[5, 0, 0, 0, 0]);
    assert!(matches!(decode_png(&bad_filter), Err(ImageError::Parse(_))));

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &[0, 0, 0, 1]);
    assert!(decode_png(&out).is_err());
}

#[test]
fn png_encoder_filter_byte_matches_filtered_bytes() {
    // Horizontal ramps make Sub/Paeth win over the last candidate (filter 4).
    // A stale scratch buffer here silently zeroes alpha in real screenshots.
    let mut img = Image::new(16, 8);
    for y in 0..8 {
        for x in 0..16 { img.set(x, y, [(x * 16) as u8, 0, 0, 255]); }
    }
    let back = decode_png(&encode_png(&img)).unwrap();
    assert_eq!(back.data, img.data);
    assert!(back.data.chunks_exact(4).all(|p| p[3] == 255));
}

#[test]
fn png_encoder_roundtrip_with_alpha() {
    let mut img = Image::new(7, 5);
    for y in 0..5 {
        for x in 0..7 {
            img.set(x, y, [(x * 31) as u8, (y * 47) as u8, (x * y * 9) as u8, (x * 36) as u8]);
        }
    }
    let bytes = encode_png(&img);
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let back = decode_png(&bytes).unwrap();
    assert_eq!((back.width, back.height), (7, 5));
    assert_eq!(back.data, img.data);
}

fn bmp(w: u32, h: i32, bpp: u16, extra: Vec<u8>, colors_used: u32, rows: Vec<Vec<u8>>) -> Vec<u8> {
    let width = w as usize;
    let height = h.unsigned_abs() as usize;
    let row_bytes = match bpp { 24 => width * 3, 32 => width * 4, _ => width };
    let stride = (row_bytes + 3) & !3;
    let offset = 14 + 40 + extra.len();
    let mut out = vec![0u8; offset + stride * height];
    out[0..2].copy_from_slice(b"BM");
    out[10..14].copy_from_slice(&(offset as u32).to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&w.to_le_bytes());
    out[22..26].copy_from_slice(&h.to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&bpp.to_le_bytes());
    out[34..38].copy_from_slice(&((stride * height) as u32).to_le_bytes());
    out[46..50].copy_from_slice(&colors_used.to_le_bytes());
    out[54..54 + extra.len()].copy_from_slice(&extra);
    for (i, row) in rows.iter().enumerate() {
        let sy = if h < 0 { i } else { height - 1 - i };
        out[offset + sy * stride..offset + sy * stride + row.len()].copy_from_slice(row);
    }
    out
}

#[test]
fn bmp_24_bottom_up_and_32_top_down() {
    let bgr = |p: [u8; 4]| -> Vec<u8> { vec![p[2], p[1], p[0]] };
    let p00 = [10, 20, 30, 255];
    let p10 = [40, 50, 60, 255];
    let p01 = [70, 80, 90, 255];
    let p11 = [100, 110, 120, 255];
    let img = decode_bmp(&bmp(2, 2, 24, vec![], 0, vec![
        [bgr(p00), bgr(p10)].concat(),
        [bgr(p01), bgr(p11)].concat(),
    ])).unwrap();
    assert_eq!(img.get(0, 0), p00);
    assert_eq!(img.get(1, 0), p10);
    assert_eq!(img.get(0, 1), p01);
    assert_eq!(img.get(1, 1), p11);

    let p32 = [1, 2, 3, 128];
    let img = decode_bmp(&bmp(1, -2, 32, vec![], 0, vec![
        vec![3, 2, 1, 128],
        vec![6, 5, 4, 64],
    ])).unwrap();
    assert_eq!(img.get(0, 0), p32);
    assert_eq!(img.get(0, 1), [4, 5, 6, 64]);
}

#[test]
fn bmp_paletted_8bit() {
    let palette = vec![0, 0, 255, 0, 0, 255, 0, 0]; // BGRA: red, green
    let img = decode_bmp(&bmp(2, 1, 8, palette, 2, vec![vec![0, 1, 0, 0]])).unwrap();
    assert_eq!(img.get(0, 0), [255, 0, 0, 255]);
    assert_eq!(img.get(1, 0), [0, 255, 0, 255]);
}

#[test]
fn bmp_rejects_hostile_headers() {
    let mut huge = vec![0u8; 54];
    huge[0..2].copy_from_slice(b"BM");
    huge[10..14].copy_from_slice(&54u32.to_le_bytes());
    huge[14..18].copy_from_slice(&40u32.to_le_bytes());
    huge[18..22].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    huge[22..26].copy_from_slice(&1i32.to_le_bytes());
    huge[28..30].copy_from_slice(&24u16.to_le_bytes());
    assert!(matches!(decode_bmp(&huge), Err(ImageError::Unsupported(_))));

    let mut truncated = bmp(2, 2, 24, vec![], 0, vec![vec![0; 8], vec![0; 8]]);
    truncated.truncate(60);
    assert!(decode_bmp(&truncated).is_err());

    let mut bad_bpp = bmp(1, 1, 24, vec![], 0, vec![vec![0; 4]]);
    bad_bpp[28..30].copy_from_slice(&16u16.to_le_bytes());
    assert!(matches!(decode_bmp(&bad_bpp), Err(ImageError::Unsupported(_))));
}
