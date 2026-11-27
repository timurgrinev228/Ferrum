//! Public-surface checks for the SDF UI primitives and 16px icons.

use ferrum_render::Raster;

const PAPER: u32 = 0xffff_ffff;
const INK: u32 = 0xff00_0000;

fn red(r: &Raster, x: i32, y: i32) -> u8 {
    r.pixels[((y as usize) * r.width + x as usize) * 4]
}

fn alpha(r: &Raster, x: i32, y: i32) -> u8 {
    r.pixels[((y as usize) * r.width + x as usize) * 4 + 3]
}

#[test]
fn rounded_rect_corners_are_partially_covered() {
    let mut r = Raster::new(48, 48, PAPER);
    r.fill_rounded_rect(6, 6, 36, 36, 10.0, INK);

    assert_eq!(red(&r, 24, 24), 0, "interior is not filled");
    assert_eq!(red(&r, 6, 6), 255, "corner outside the arc should be empty");

    let partial = red(&r, 9, 8);
    assert!(partial > 0 && partial < 255, "corner pixel is not antialiased: {partial}");

    // Symmetry across all corners with the same radius.
    assert_eq!(red(&r, 41, 6), red(&r, 6, 6));
    assert_eq!(red(&r, 6, 41), red(&r, 6, 6));
    assert_eq!(red(&r, 41, 41), red(&r, 6, 6));
}

#[test]
fn rounded_rect_stroke_is_thin_and_does_not_fill_center() {
    let mut r = Raster::new(48, 48, PAPER);
    r.stroke_rounded_rect(6, 6, 36, 36, 10.0, 1.5, INK);

    assert_eq!(red(&r, 24, 24), 255);
    let edge = red(&r, 6, 24);
    assert!(edge > 0 && edge < 200, "1.5px edge should be soft but visible: {edge}");
    assert_eq!(red(&r, 10, 24), 255, "stroke band is too wide");
    assert_eq!(red(&r, 6, 6), 255, "outer corner should stay clear");
}

#[test]
fn circle_antialiasing_softens_the_diagonal_but_keeps_the_center() {
    let mut r = Raster::new(40, 40, PAPER);
    r.fill_circle_aa(20, 20, 9.0, INK);

    assert_eq!(red(&r, 20, 20), 0);
    assert_eq!(red(&r, 10, 20), 255, "pixel outside the radius must be empty");
    let diagonal = red(&r, 13, 13);
    assert!(diagonal > 0 && diagonal < 255, "diagonal edge is not soft: {diagonal}");
}

#[test]
fn icons_are_clipped_to_the_16px_cell() {
    let icons: [(&str, fn(&mut Raster, i32, i32, u32)); 8] = [
        ("arrow_left", Raster::icon_arrow_left),
        ("arrow_right", Raster::icon_arrow_right),
        ("reload", Raster::icon_reload),
        ("close", Raster::icon_close),
        ("plus", Raster::icon_plus),
        ("lock", Raster::icon_lock),
        ("search", Raster::icon_search),
        ("menu_dots", Raster::icon_menu_dots),
    ];

    for (name, draw) in icons {
        let mut r = Raster::new(24, 24, 0);
        draw(&mut r, 4, 4, INK);
        let mut pixels = 0;
        for y in 0..24 {
            for x in 0..24 {
                let a = alpha(&r, x, y);
                let inside = (4..20).contains(&x) && (4..20).contains(&y);
                assert!(!(a > 0 && !inside), "{name} painted outside its cell at ({x}, {y})");
                if a > 0 { pixels += 1; }
            }
        }
        assert!(pixels > 10, "{name} produced no ink");
    }
}

#[test]
fn star_fill_differs_from_stroke() {
    let mut outline = Raster::new(16, 16, 0);
    let mut filled = Raster::new(16, 16, 0);
    outline.icon_star(0, 0, INK, false);
    filled.icon_star(0, 0, INK, true);

    assert_eq!(alpha(&outline, 8, 8), 0, "outline star should be hollow at its centre");
    assert!(alpha(&filled, 8, 8) > 0, "filled star should cover its centre");
}
