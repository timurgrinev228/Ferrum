use ferrum_codec::{decode, Media};

#[test]
fn mp3_and_mp4() {
    let mp3 = decode("audio/mpeg", include_bytes!("data/tone.mp3")).unwrap();
    match mp3 {
        Media::Audio(a) => {
            assert_eq!(a.sample_rate, 44100);
            assert!(a.samples.len() > 1000);
        }
        _ => panic!("expected audio"),
    }

    let mp4 = decode("video/mp4", include_bytes!("data/clip.mp4")).unwrap();
    match mp4 {
        Media::Video(v) => {
            assert!(!v.frames.is_empty());
            assert_eq!(v.width, 16);
            assert!(v.frames[0].get(8, 8)[0] > 200);
        }
        _ => panic!("expected video"),
    }
}
