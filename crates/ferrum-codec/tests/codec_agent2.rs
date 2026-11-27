//! Extra codec coverage: PCM WAV, MP3 headers, video poster fallback,
//! unsupported WebP, and malformed inputs.

use ferrum_codec::{
    decode, decode_wav, decode_with_poster, sniff, sniff_media, to_mono, Audio, CodecError, Media,
};

#[test]
fn wav_pcm_roundtrip_and_mono_mix() {
    let source = Audio {
        sample_rate: 44_100,
        channels: 2,
        bits: 16,
        samples: vec![100, -100, 200, 0, 400, 200],
    };
    let wav = source.to_wav();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(sniff("", &wav), "audio/wav");

    match decode("audio/wav", &wav).unwrap() {
        Media::Audio(audio) => {
            assert_eq!(audio.sample_rate, 44_100);
            assert_eq!(audio.channels, 2);
            assert_eq!(audio.bits, 16);
            assert_eq!(audio.samples, source.samples);
            assert_eq!(to_mono(&audio), vec![0, 100, 300]);
        }
        _ => panic!("expected audio"),
    }
}

#[test]
fn mp3_header_sniff_and_decode() {
    let tone = include_bytes!("data/tone.mp3");
    assert_eq!(sniff_media("", tone), "audio/mpeg");

    let mut frame_header = vec![0xff, 0xfb, 0x90, 0x64];
    frame_header.resize(512, 0);
    assert_eq!(sniff_media("", &frame_header), "audio/mpeg");
    assert_eq!(
        sniff_media("", b"ID3\x03\x00\x00\x00\x00\x00\x00"),
        "audio/mpeg"
    );

    match decode("audio/mpeg", tone).unwrap() {
        Media::Audio(audio) => {
            assert_eq!(audio.sample_rate, 44_100);
            assert_eq!(audio.channels, 2);
            assert_eq!(audio.bits, 16);
            assert!(audio.samples.len() > 1000);
        }
        _ => panic!("expected audio"),
    }
}

#[test]
fn video_failure_leaves_poster_decodable() {
    let video = decode("video/mp4", include_bytes!("data/clip.mp4")).unwrap();
    match video {
        Media::Video(v) => {
            assert!(!v.frames.is_empty());
            assert_eq!(v.width, 16);
        }
        _ => panic!("expected video"),
    }

    let broken = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2";
    assert_eq!(sniff_media("", broken), "video/mp4");
    match decode("video/mp4", broken) {
        Err(CodecError::Decode(message)) => assert!(message.contains("ffmpeg video failed")),
        other => panic!("expected decode error, got {other:?}"),
    }

    let mut image = ferrum_image::Image::new(2, 2);
    image.set(0, 0, [255, 0, 0, 255]);
    let poster = ferrum_image::encode_png(&image);
    match decode_with_poster("video/mp4", broken, Some(&poster)).unwrap() {
        Media::Video(fallback) => {
            assert_eq!(fallback.frames.len(), 1);
            assert_eq!(fallback.width, 2);
            assert_eq!(fallback.height, 2);
            assert_eq!(fallback.frames[0].get(0, 0), [255, 0, 0, 255]);
        }
        _ => panic!("expected poster video"),
    }
    match decode("image/png", &poster).unwrap() {
        Media::Image(decoded) => {
            assert_eq!(decoded.width, 2);
            assert_eq!(decoded.height, 2);
            assert_eq!(decoded.get(0, 0), [255, 0, 0, 255]);
        }
        _ => panic!("expected poster image"),
    }
}

#[test]
fn webp_is_sniffed_but_unsupported() {
    let mut webp = Vec::new();
    webp.extend_from_slice(b"RIFF");
    webp.extend_from_slice(&32u32.to_le_bytes());
    webp.extend_from_slice(b"WEBPVP8 ");
    webp.extend_from_slice(&8u32.to_le_bytes());
    webp.extend_from_slice(&[0u8; 16]);

    assert_eq!(sniff("", &webp), "image/webp");
    assert_eq!(sniff_media("", &webp), "image/webp");
    match decode("", &webp) {
        Err(CodecError::Decode(message)) => assert!(message.contains("WebP")),
        other => panic!("expected WebP decode error, got {other:?}"),
    }
}

#[test]
fn broken_inputs_return_errors_without_panicking() {
    assert_eq!(sniff("", b""), "application/octet-stream");
    assert_eq!(sniff("", b"RIFF"), "application/octet-stream");
    assert_eq!(sniff_media("", b"\xff"), "application/octet-stream");

    match decode("audio/wav", b"RIFF\x00\x00\x00\x00JUNK") {
        Err(CodecError::Decode(message)) => assert!(message.contains("bad WAV header")),
        other => panic!("expected WAV header error, got {other:?}"),
    }
    match decode("audio/wav", b"RIFF") {
        Err(CodecError::Decode(message)) => assert!(message.contains("truncated WAV header")),
        other => panic!("expected truncated header error, got {other:?}"),
    }
    let no_fmt = b"RIFF\x20\x00\x00\x00WAVEdata\x04\x00\x00\x00\x01\x00\x02\x00";
    match decode_wav(no_fmt) {
        Err(CodecError::Decode(message)) => assert!(message.contains("no fmt chunk")),
        other => panic!("expected missing fmt error, got {other:?}"),
    }
    match decode("", b"random bytes") {
        Err(CodecError::Unsupported(mime)) => assert_eq!(mime, "application/octet-stream"),
        other => panic!("expected unsupported error, got {other:?}"),
    }

    let source = Audio {
        sample_rate: 8_000,
        channels: 1,
        bits: 16,
        samples: vec![1, -1, 2, -2, 3, -3],
    };
    let mut truncated = source.to_wav();
    truncated.truncate(truncated.len() - 1);
    match decode("audio/wav", &truncated).unwrap() {
        Media::Audio(audio) => assert_eq!(audio.samples.len(), 5),
        _ => panic!("expected audio"),
    }
}
