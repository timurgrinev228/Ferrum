use ferrum_image::decode;

#[test]
fn jpeg_gif_webp() {
    let jpeg = decode(include_bytes!("data/test.jpg")).unwrap();
    assert_eq!((jpeg.width, jpeg.height), (4, 4));
    assert!(jpeg.get(2, 2)[0] > 200);
    assert!(jpeg.get(2, 2)[2] < 80);

    let gif = decode(include_bytes!("data/test.gif")).unwrap();
    assert_eq!((gif.width, gif.height), (4, 4));
    assert!(gif.get(2, 2)[2] > 200);

    let webp = decode(include_bytes!("data/test.webp")).unwrap();
    assert_eq!((webp.width, webp.height), (4, 4));
    eprintln!("webp px={:?}", webp.get(2, 2));
    assert!(webp.get(2, 2)[1] > 120);
}
