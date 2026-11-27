use ferrum_codec::{
    decode, decode_audio_ffmpeg, decode_audio_pipe, decode_video_with_poster, decode_wav, decode_with_poster,
    decode_wav_stream, mp3_info, poster_frame, sniff_media, to_mono, Mp3Frames, WavStream,
};
use std::io::Cursor;

fn wav(format: u16, bits: u16, channels: u16, rate: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + payload.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&(16u32).to_le_bytes());
    out.extend_from_slice(&format.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate as u32 * channels as u32 * (bits / 8) as u32).to_le_bytes());
    out.extend_from_slice(&(channels * (bits / 8)).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn wav_formats_and_normalization() {
    // 8-bit unsigned: 0 -> -32768, 128 -> 0, 255 -> 32512.
    let a = decode_wav(&wav(1, 8, 1, 8000, &[0, 128, 255])).unwrap();
    assert_eq!(a.samples, vec![-32768, 0, 32512]);
    assert_eq!(a.bits, 16);

    // 24-bit signed with sign extension.
    let mut pcm24 = Vec::new();
    for v in [0i32, 0x7f_ffff, -1] {
        pcm24.extend_from_slice(&(v as u32 & 0x00ff_ffff).to_le_bytes()[..3]);
    }
    let b = decode_wav(&wav(1, 24, 1, 44100, &pcm24)).unwrap();
    assert_eq!(b.samples[1], 32767);
    assert_eq!(b.samples[2], -1);

    // 32-bit float clamped to i16 range.
    let mut pcmf = Vec::new();
    for f in [-2.0f32, 0.5, 2.0] { pcmf.extend_from_slice(&f.to_le_bytes()); }
    let c = decode_wav(&wav(3, 32, 1, 48000, &pcmf)).unwrap();
    assert_eq!(c.samples, vec![-32767, 16383, 32767]);
}

#[test]
fn wav_streaming_chunk_boundaries_and_truncation() {
    let original = ferrum_codec::Audio { sample_rate: 22050, channels: 2, bits: 16, samples: vec![100, -100, 3, -3] };
    let bytes = original.to_wav();

    let mut stream = WavStream::new();
    for b in &bytes { stream.push(&[*b]).unwrap(); }
    let rebuilt = stream.finish().unwrap();
    assert_eq!(rebuilt.samples, original.samples);
    assert_eq!(rebuilt.sample_rate, 22050);
    assert_eq!(rebuilt.channels, 2);

    let from_reader = decode_wav_stream(Cursor::new(&bytes)).unwrap();
    assert_eq!(from_reader.samples, original.samples);

    // Declares a huge data chunk but supplies two samples: no panic, no OOM.
    let mut broken = wav(1, 16, 1, 8000, &[]);
    let at = broken.len() - 4;
    broken.truncate(at);
    broken.extend_from_slice(&0xffff_fff0u32.to_le_bytes());
    broken.extend_from_slice(&7i16.to_le_bytes());
    broken.extend_from_slice(&(-9i16).to_le_bytes());
    let partial = decode_wav(&broken).unwrap();
    assert_eq!(partial.samples, vec![7, -9]);
}

#[test]
fn wav_rejects_broken_metadata() {
    assert!(decode_wav(b"RIFFnotwave....").is_err());
    let mut bad_rate = wav(1, 16, 1, 8000, &[0, 0]);
    bad_rate[24..28].copy_from_slice(&0u32.to_le_bytes());
    assert!(decode_wav(&bad_rate).is_err());
    let mut bad_channels = wav(1, 16, 1, 8000, &[0, 0]);
    bad_channels[22..24].copy_from_slice(&0u16.to_le_bytes());
    assert!(decode_wav(&bad_channels).is_err());
    let bad_format = wav(7, 16, 1, 8000, &[0, 0]);
    assert!(decode_wav(&bad_format).is_err());
}

#[test]
fn rifx_big_endian_wav() {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFX");
    out.extend_from_slice(&40u32.to_be_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&8000u32.to_be_bytes());
    out.extend_from_slice(&16000u32.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&4u32.to_be_bytes());
    out.extend_from_slice(&1i16.to_be_bytes());
    out.extend_from_slice(&(-1i16).to_be_bytes());
    let a = decode_wav(&out).unwrap();
    assert_eq!(a.sample_rate, 8000);
    assert_eq!(a.samples, vec![1, -1]);
}

#[test]
fn mp3_frame_scan_and_reject() {
    let mp3 = include_bytes!("data/tone.mp3");
    let frames: Vec<_> = Mp3Frames::new(mp3).collect();
    assert!(frames.len() > 10, "expected several frames, got {}", frames.len());
    assert!(frames.iter().all(|f| f.len >= 4 && f.offset + f.len <= mp3.len()));
    assert!(frames.iter().all(|f| f.sample_rate == 44100));
    assert_eq!(mp3_info(mp3), Some((44100, frames[0].channels)));
    assert!(sniff_media("application/octet-stream", mp3) == "audio/mpeg");

    let junk = b"\xff\xfb\x90\x64garbagegarbage";
    assert!(Mp3Frames::new(junk).count() == 0 || Mp3Frames::new(junk).next().unwrap().len < junk.len());
    assert!(decode("audio/mpeg", b"\xff\xfb\x00\x00junk").is_err());
}

#[test]
fn mp3_decode_paths() {
    let mp3 = include_bytes!("data/tone.mp3");
    let a = decode_audio_ffmpeg(mp3).unwrap();
    assert_eq!(a.sample_rate, 44100);
    assert_eq!(a.channels, 2);
    assert!(a.samples.len() > 1000);
    assert!(!to_mono(&a).is_empty());

    match decode("audio/mpeg", mp3).unwrap() {
        ferrum_codec::Media::Audio(b) => assert_eq!(b.samples.len(), a.samples.len()),
        _ => panic!("expected audio"),
    }

    let piped = decode_audio_pipe(Cursor::new(mp3.to_vec())).unwrap();
    assert!(piped.samples.len() > 1000);
    assert!((piped.samples.len() as i64 - a.samples.len() as i64).abs() < 4096);
}

#[test]
fn video_poster_fallback() {
    let mut img = ferrum_image::Image::new(4, 3);
    img.set(1, 1, [255, 0, 0, 255]);
    let png = ferrum_image::encode_png(&img);

    let one = poster_frame(&png, 0, 0).unwrap();
    assert_eq!((one.width, one.height), (4, 3));
    let resized = poster_frame(&png, 8, 6).unwrap();
    assert_eq!((resized.width, resized.height), (8, 6));

    let fallback = decode_video_with_poster(b"not a video", Some(&png), 1).unwrap();
    assert_eq!(fallback.frames.len(), 1);
    assert_eq!(fallback.frames[0].get(1, 1)[0], 255);

    assert!(decode_video_with_poster(b"not a video", None, 1).is_err());

    let clip = include_bytes!("data/clip.mp4");
    let video = decode_video_with_poster(clip, Some(&png), 1).unwrap();
    assert!(!video.frames.is_empty());
    assert_eq!(video.width, 16);
}

#[test]
fn unsupported_and_poster_dispatch() {
    assert!(decode("application/octet-stream", b"random").is_err());
    let mut img = ferrum_image::Image::new(2, 2);
    img.set(0, 0, [0, 255, 0, 255]);
    let png = ferrum_image::encode_png(&img);
    let media = decode_with_poster("video/mp4", b"broken", Some(&png)).unwrap();
    match media {
        ferrum_codec::Media::Video(v) => assert_eq!(v.frames.len(), 1),
        _ => panic!("expected video"),
    }
}
