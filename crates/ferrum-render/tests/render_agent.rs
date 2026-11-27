//! Agent checks for kerning, LCD subpixel coverage, the bounded glyph cache,
//! and Unicode fallback coverage. Uses only the crate's public surface.

use ferrum_render::{
    clear_caches, glyph_cache_stats, has_ttf_font, has_subpixel_antialiasing,
    measure_text, Raster,
};

const PAPER: u32 = 0xffff_ffff;
const INK: u32 = 0xff00_0000;

fn ink(r: &Raster) -> usize {
    r.pixels.chunks_exact(4).filter(|p| p[..3].iter().any(|&v| v < 250)).count()
}

fn fringes(r: &Raster) -> usize {
    r.pixels.chunks_exact(4).filter(|p| {
        let (mut lo, mut hi) = (255u8, 0u8);
        for &v in &p[..3] { lo = lo.min(v); hi = hi.max(v); }
        hi.saturating_sub(lo) > 6
    }).count()
}

fn draw(text: &str, size: f32, subpixel: bool) -> Raster {
    let mut r = Raster::new(128, 48, PAPER);
    r.text_with_aa(4, 4, text, INK, size, false, subpixel);
    r
}

#[test]
fn kerning_is_applied_when_measuring() {
    let a = measure_text("A", 16.0, false);
    let v = measure_text("V", 16.0, false);
    let av = measure_text("AV", 16.0, false);
    assert!(a + v - av > 0.3, "AV kern missing: {a} + {v} -> {av}");

    let t = measure_text("T", 16.0, false);
    let o = measure_text("o", 16.0, false);
    let to = measure_text("To", 16.0, false);
    assert!(t + o - to > 0.3, "To kern missing: {t} + {o} -> {to}");

    assert!((measure_text("AV\nAV", 16.0, false) - av).abs() < 0.01);
}

#[test]
fn subpixel_mode_keeps_coloured_edge_coverage() {
    // Subpixel AA is opt-in since its RGB blit loses thin glyphs on dark
    // backgrounds; the mode itself must still produce fringed text when
    // explicitly requested.
    let gray = draw("Привет", 18.0, false);
    let lcd = draw("Привет", 18.0, true);
    let g = fringes(&gray);
    let s = fringes(&lcd);
    assert!(ink(&lcd) > 50, "subpixel pass drew no text");
    assert!(s > 0, "subpixel raster has no RGB fringe");
    assert!(s > g, "subpixel fringe {s} should exceed grayscale fringe {g}");
    unsafe {
        std::env::set_var("FERRUM_SUBPIXEL", "1");
    }
    assert!(has_subpixel_antialiasing(12.0));
    assert!(has_subpixel_antialiasing(64.0));
    unsafe {
        std::env::set_var("FERRUM_SUBPIXEL", "0");
    }
    assert!(!has_subpixel_antialiasing(12.0));
    unsafe {
        std::env::remove_var("FERRUM_SUBPIXEL");
    }
    assert!(!has_subpixel_antialiasing(12.0));
}

#[test]
fn glyph_cache_is_bounded_and_reuses_hot_entries() {
    clear_caches();
    let (_, cap, _, _) = glyph_cache_stats();
    assert!(cap > 0);
    let mut scratch = Raster::new(1, 1, PAPER);
    let chars: Vec<char> = (0..cap + 64)
        .filter_map(|i| char::from_u32(0x4e00 + i as u32))
        .collect();
    for ch in &chars {
        scratch.text(0, 0, &ch.to_string(), INK, 16.0, false);
    }
    let (len, cap, _, misses) = glyph_cache_stats();
    assert!(len <= cap, "cache grew to {len} of {cap}");
    assert!(misses as usize >= cap, "cache never filled: {misses} misses");

    let (_, _, hits_before, _) = glyph_cache_stats();
    for ch in chars.iter().rev().take(16) {
        scratch.text(0, 0, &ch.to_string(), INK, 16.0, false);
    }
    let (_, _, hits_after, _) = glyph_cache_stats();
    assert!(hits_after > hits_before, "recent glyphs should hit the cache");
}

#[test]
fn cyrillic_symbols_and_cjk_draw_real_outlines() {
    assert!(has_ttf_font());
    let mut seen = Vec::new();
    for ch in ['П', 'Ш', 'ё', '—', '⚡', '✓', '⌘', '语'] {
        let r = draw(&ch.to_string(), 20.0, false);
        let count = ink(&r);
        assert!(count > 4, "no outline for U+{:04X}: {count} px", ch as u32);
        seen.push(count);
    }
    let p = draw("П", 20.0, false);
    let sh = draw("Ш", 20.0, false);
    assert_ne!(ink(&p), ink(&sh), "П and Ш must not share a glyph");
}
