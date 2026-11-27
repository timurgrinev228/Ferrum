//! Glyph-coverage integration tests: Cyrillic, Greek, symbols, emoji fallback,
//! text metrics and kerning. Uses only the crate's public surface.

use ferrum_render::{font_ascent, font_line_height, has_ttf_font, measure_text, Raster};

const PAPER: u32 = 0xffff_ffff;
const INK: u32 = 0xff00_0000;
const X: i32 = 40;
const Y: i32 = 90;

fn draw(text: &str, size: f32, bold: bool) -> Raster {
    let mut r = Raster::new(512, 256, PAPER);
    r.text(X, Y, text, INK, size, bold);
    r
}

fn is_ink(p: &[u8]) -> bool { p[..3].iter().any(|&v| v < 250) }

fn bbox(r: &Raster) -> Option<(usize, usize, usize, usize)> {
    let (mut x0, mut y0, mut x1, mut y1) = (r.width, r.height, 0, 0);
    for y in 0..r.height {
        for x in 0..r.width {
            if is_ink(&r.pixels[(y * r.width + x) * 4..]) {
                x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y);
            }
        }
    }
    (x0 <= x1 && y0 <= y1).then_some((x0, y0, x1, y1))
}

fn ink(r: &Raster) -> usize { r.pixels.chunks_exact(4).filter(|p| is_ink(p)).count() }

fn pattern(r: &Raster) -> Vec<bool> { r.pixels.chunks_exact(4).map(is_ink).collect() }

fn glyph_check(ch: char, size: f32, min_ink: usize) -> Raster {
    let r = draw(&ch.to_string(), size, false);
    let b = bbox(&r).unwrap_or_else(|| panic!("no glyph outline for U+{:04X}", ch as u32));
    assert!(b.2 - b.0 >= 5 && b.3 - b.1 >= 8, "flat glyph U+{:04X}: {:?}", ch as u32, b);
    assert!(ink(&r) > min_ink, "glyph U+{:04X} has too little ink", ch as u32);
    r
}

/// Right edge of a rendered pair minus the right edge of the same two glyphs
/// placed at their unkerned advances. Positive means kerning pulled them
/// together compared with plain advance placement.
fn kern_delta(pair: &str, size: f32) -> i32 {
    let kerned = draw(pair, size, false);
    let right = |r: &Raster| bbox(r).map(|b| b.2 as i32).unwrap_or(0);
    let kerned_right = right(&kerned);
    let first_advance = measure_text(&pair[..1], size, false).round() as i32;
    let mut plain = Raster::new(512, 256, PAPER);
    plain.text(X, Y, &pair[..1], INK, size, false);
    plain.text(X + first_advance, Y, &pair[1..], INK, size, false);
    right(&plain) - kerned_right
}

#[test]
fn ttf_face_with_unicode_coverage_is_loaded() {
    assert!(has_ttf_font(), "expected a system TTF face for Unicode coverage");
    assert!(font_ascent(16.0) > 0.0 && font_ascent(16.0) < 16.0);
    assert!(font_line_height(16.0) > font_ascent(16.0));
}

#[test]
fn cyrillic_outlines_are_distinct_and_visible() {
    for ch in ['П', 'р', 'и', 'в', 'е', 'т', 'м', 'ё', 'я'] {
        glyph_check(ch, 24.0, 20);
    }
    let dash = draw("—", 24.0, false);
    let db = bbox(&dash).expect("em dash should have ink");
    assert!(db.2 - db.0 > 15, "em dash too short: {:?}", db);
    assert!(ink(&dash) > 10);
    assert_ne!(pattern(&glyph_check('П', 24.0, 20)), pattern(&glyph_check('Ш', 24.0, 20)));
    assert_ne!(pattern(&glyph_check('и', 24.0, 20)), pattern(&glyph_check('м', 24.0, 20)));
    assert_ne!(pattern(&glyph_check('е', 24.0, 20)), pattern(&glyph_check('ё', 24.0, 20)));
    let line = draw("Привет мир", 24.0, false);
    let b = bbox(&line).expect("Cyrillic run should produce ink");
    assert!(b.2 - b.0 > 100, "Cyrillic run implausibly narrow: {:?}", b);
    assert!(ink(&line) > 300);
}

#[test]
fn greek_outlines_are_distinct_and_visible() {
    for ch in ['Ω', 'α', 'β', 'π', 'Σ', 'Δ', 'λ', 'ω', 'ε'] {
        glyph_check(ch, 24.0, 20);
    }
    assert_ne!(pattern(&glyph_check('Ω', 24.0, 20)), pattern(&glyph_check('O', 24.0, 20)));
    assert_ne!(pattern(&glyph_check('α', 24.0, 20)), pattern(&glyph_check('a', 24.0, 20)));
    assert_ne!(pattern(&glyph_check('π', 24.0, 20)), pattern(&glyph_check('n', 24.0, 20)));
    let word = draw("Ελληνικά", 24.0, false);
    assert!(bbox(&word).is_some() && ink(&word) > 300);
    assert!(measure_text("Ελληνικά", 24.0, false) > 50.0);
}

#[test]
fn symbol_fallback_draws_miscellaneous_glyphs() {
    for ch in ['⚡', '✓', '⚙', '★', '☀', '♥', '⌘', '∞', '€', '«', '»'] {
        glyph_check(ch, 24.0, 15);
    }
    assert_ne!(pattern(&glyph_check('⚡', 24.0, 15)), pattern(&glyph_check('✓', 24.0, 15)));
    assert_ne!(pattern(&glyph_check('★', 24.0, 15)), pattern(&glyph_check('☀', 24.0, 15)));
    let mixed = draw("Привет ⚡ ✓ «мир»", 24.0, false);
    assert!(ink(&mixed) > 300, "mixed script + symbols should render");
}

#[test]
fn emoji_pictograph_uses_symbol_face_not_tofu() {
    let eye = glyph_check('👁', 24.0, 40);
    let smile = draw("😀", 24.0, false);
    let tofu = draw("\u{10ffff}", 24.0, false);
    let width = |r: &Raster| bbox(r).map(|b| b.2 - b.0).unwrap_or(0);
    assert!(width(&eye) > width(&tofu) + 3, "👁 should use a real pictograph, not tofu");
    assert_ne!(pattern(&eye), pattern(&smile), "👁 and unsupported emoji must differ");
    assert_ne!(pattern(&eye), pattern(&tofu));
    let combo = draw("👁 ⚡ готово", 24.0, false);
    assert!(ink(&combo) > 250);
}

#[test]
fn unsupported_emoji_keeps_usable_advance_and_fallback_ink() {
    for ch in ['😀', '🚀', '🦄', '\u{10ffff}'] {
        assert!(measure_text(&ch.to_string(), 24.0, false) > 0.0);
        let r = draw(&ch.to_string(), 24.0, false);
        assert!(bbox(&r).is_some(), "fallback outline missing for U+{:04X}", ch as u32);
        assert!(ink(&r) > 10);
    }
    assert!(measure_text("😀🚀", 24.0, false) > measure_text("😀", 24.0, false));
}

#[test]
fn text_width_scales_with_size_and_bold() {
    let text = "Привет мир";
    let sizes = [12.0, 16.0, 24.0, 32.0];
    let mut prev = 0.0;
    for &size in &sizes {
        let w = measure_text(text, size, false);
        assert!(w > prev, "width must grow with size: {size}");
        prev = w;
    }
    let ratio = measure_text(text, 32.0, false) / measure_text(text, 16.0, false);
    assert!((ratio - 2.0).abs() < 0.05, "width should scale linearly: {ratio}");
    let regular = measure_text(text, 16.0, false);
    let bold = measure_text(text, 16.0, true);
    assert!(bold >= regular - 0.5 && bold < regular * 1.5, "bold advance: {regular} -> {bold}");
    let r = Raster::new(1, 1, PAPER);
    assert_eq!(r.text_width(text, 16.0), regular.ceil() as i32);
    assert_eq!(r.text_width_styled(text, 16.0, true), bold.ceil() as i32);
}

#[test]
fn text_width_handles_newlines_tabs_and_empty_strings() {
    assert_eq!(measure_text("", 16.0, false), 0.0);
    let a = measure_text("a", 16.0, false);
    let b = measure_text("b", 16.0, false);
    let space = measure_text(" ", 16.0, false);
    assert!((measure_text("a\nb", 16.0, false) - a.max(b)).abs() < 0.01);
    assert!((measure_text("a\tb", 16.0, false) - (a + 4.0 * space + b)).abs() < 0.01);
    assert!((measure_text("a\rb", 16.0, false) - measure_text("ab", 16.0, false)).abs() < 0.01);
    let one_line = measure_text("Привет мир", 16.0, false);
    let two_lines = measure_text("Привет\nмир", 16.0, false);
    assert!(two_lines < one_line);
}

#[test]
fn kerning_pulls_known_pairs_together_in_raster() {
    for pair in ["To", "Ta", "AV", "LT"] {
        let delta = kern_delta(pair, 64.0);
        assert!(delta >= 2, "expected negative kerning for {pair}, delta={delta}");
    }
    let plain_delta = kern_delta("ii", 64.0);
    assert!(plain_delta.abs() <= 2, "unchanged pair should not shift: {plain_delta}");
}
