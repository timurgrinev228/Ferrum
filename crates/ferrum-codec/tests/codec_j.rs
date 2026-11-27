//! Section J: native container metadata, cover-art posters, codec fuzz corpus.

use ferrum_codec::{
    VideoCodec, VideoInfo, cover_art, native_poster, opus_info, video_info,
};
use ferrum_image::{Image, encode_png};
use std::panic::{AssertUnwindSafe, catch_unwind};

fn mp4box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

#[test]
fn h264_clip_info_is_read_natively() {
    let info = video_info(include_bytes!("data/clip.mp4")).unwrap();
    assert_eq!(info.codec, VideoCodec::H264);
    assert_eq!((info.width, info.height), (16, 16));
}

#[test]
fn cover_art_becomes_poster_without_ffmpeg() {
    let mut img = Image::new(3, 2);
    img.set(1, 0, [200, 10, 20, 255]);
    let png = encode_png(&img);

    let mut data_atom = vec![0u8; 8]; // version/flags + type indicator
    data_atom.extend_from_slice(&png);
    let covr = mp4box(b"covr", &mp4box(b"data", &data_atom));
    let ilst = mp4box(b"ilst", &covr);
    let mut meta = vec![0u8; 4];
    meta.extend_from_slice(&ilst);
    let moov = mp4box(b"moov", &mp4box(b"udta", &mp4box(b"meta", &meta)));
    let ftyp = mp4box(b"ftyp", b"isom\x00\x00\x02\x00isomiso2");
    let mut file = ftyp;
    file.extend_from_slice(&moov);

    assert_eq!(cover_art(&file), Some(png.as_slice()));
    let video = native_poster(&file).unwrap().unwrap();
    assert_eq!((video.width, video.height), (3, 2));
    assert_eq!(video.frames[0].get(1, 0), [200, 10, 20, 255]);
}

#[test]
fn opus_and_webm_identification() {
    let mut opus = b"OggS".to_vec();
    opus.extend_from_slice(b"OpusHead");
    opus.extend_from_slice(&[1, 2]);
    opus.extend_from_slice(&0u16.to_le_bytes());
    opus.extend_from_slice(&48_000u32.to_le_bytes());
    opus.extend_from_slice(&[0, 0, 0]);
    let info = opus_info(&opus).unwrap();
    assert_eq!((info.channels, info.sample_rate), (2, 48_000));

    let mut webm = vec![0x1a, 0x45, 0xdf, 0xa3];
    webm.extend_from_slice(b"V_AV1");
    webm.extend_from_slice(&[0xb0, 0x02, 0x01, 0x00]); // PixelWidth 256
    webm.extend_from_slice(&[0xba, 0x02, 0x00, 0x80]); // PixelHeight 128
    let info: VideoInfo = video_info(&webm).unwrap();
    assert_eq!(info.codec, VideoCodec::Av1);
    assert_eq!((info.width, info.height), (256, 128));
}

#[test]
fn container_fuzz_never_panics() {
    let seed = include_bytes!("data/clip.mp4");
    let mut state = 0xDEAD_BEEFu64;
    for case in 0..500 {
        let mut data = seed.to_vec();
        for _ in 0..4 {
            state ^= state << 13; state ^= state >> 7; state ^= state << 17;
            let i = (state as usize) % data.len();
            data[i] ^= (state >> 21) as u8;
        }
        if case % 7 == 0 { data.truncate((state as usize) % data.len()); }
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _ = video_info(&data);
            let _ = cover_art(&data);
            let _ = native_poster(&data);
            let _ = opus_info(&data);
        }));
        assert!(r.is_ok(), "container fuzz case {case} panicked");
    }
}
