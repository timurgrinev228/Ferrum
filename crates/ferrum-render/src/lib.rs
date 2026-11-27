//! Software rasteriser: RGBA surface, rectangle/line drawing and Unicode text.
//!
//! Text is rendered with TTF outlines through `fontdue`. System fonts are
//! discovered at runtime (DejaVu Sans first, then Noto/Liberation/Adwaita);
//! a small symbol fallback font covers characters absent from the main face.
//! The original 5x7 bitmap font remains as a last-resort fallback.
//!
//! Drawing also supports a retained `CommandBuffer` of GPU-ready commands, a
//! `Canvas2D` recorder, and a CSS-like filter stack (blur, drop shadow,
//! backdrop filter, mix-blend modes). Opaque surface fills use runtime-checked
//! SSE2/AVX2 paths with a scalar fallback.

use ferrum_image::{Image, encode_png};
use fontdue::{Font, FontSettings};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64 as arch;
#[cfg(target_arch = "x86")]
use std::arch::x86 as arch;

const GLYPH_CACHE_CAP: usize = 4096;
const AUX_CACHE_CAP: usize = 8192;
/// Subpixel coverage is kept for UI sizes; larger runs use grayscale to avoid
/// coloured fringing on high-DPI panels.
#[allow(dead_code)] // retained for the opt-in subpixel mode
const SUBPIXEL_MAX_PX: f32 = 32.0;

pub fn rgba(c: u32) -> [u8; 4] { [(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8] }

/// Fill a byte slice with a repeated RGBA quad. SIMD paths are entered only
/// after a runtime feature check: SSE2 is baseline on x86_64 but not on i686,
/// and AVX2 is always optional. Non-x86 targets use the scalar loop.
fn fill_rgba(dst: &mut [u8], c: [u8; 4]) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        static HAS_AVX2: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static HAS_SSE2: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if dst.len() >= 32 && *HAS_AVX2.get_or_init(|| std::arch::is_x86_feature_detected!("avx2")) {
            unsafe { fill_rgba_avx2(dst.as_mut_ptr(), dst.len(), c) };
            return;
        }
        if dst.len() >= 16 && *HAS_SSE2.get_or_init(|| std::arch::is_x86_feature_detected!("sse2")) {
            unsafe { fill_rgba_sse2(dst.as_mut_ptr(), dst.len(), c) };
            return;
        }
    }
    for px in dst.chunks_exact_mut(4) { px.copy_from_slice(&c); }
    let tail = dst.len() / 4 * 4;
    for (i, &b) in dst[tail..].iter_mut().zip(c.iter().cycle()) { *i = b; }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn fill_rgba_avx2(ptr: *mut u8, len: usize, c: [u8; 4]) {
    let v = arch::_mm256_set1_epi32(i32::from_ne_bytes(c));
    let mut i = 0;
    while i + 32 <= len {
        unsafe { arch::_mm256_storeu_si256(ptr.add(i).cast::<arch::__m256i>(), v) };
        i += 32;
    }
    while i + 4 <= len {
        unsafe { std::ptr::copy_nonoverlapping(c.as_ptr(), ptr.add(i), 4) };
        i += 4;
    }
    for j in 0..len - i { unsafe { *ptr.add(i + j) = c[j] }; }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse2")]
unsafe fn fill_rgba_sse2(ptr: *mut u8, len: usize, c: [u8; 4]) {
    let v = arch::_mm_set1_epi32(i32::from_ne_bytes(c));
    let mut i = 0;
    while i + 16 <= len {
        unsafe { arch::_mm_storeu_si128(ptr.add(i).cast::<arch::__m128i>(), v) };
        i += 16;
    }
    while i + 4 <= len {
        unsafe { std::ptr::copy_nonoverlapping(c.as_ptr(), ptr.add(i), 4) };
        i += 4;
    }
    for j in 0..len - i { unsafe { *ptr.add(i + j) = c[j] }; }
}

/// Glyph slots: 0 = regular face, 1 = bold face, 2.. = fallback faces, 255 = bitmap.
const SLOT_BITMAP: u8 = 255;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey { ch: char, size_q: u16, slot: u8, subpixel: bool }

#[derive(Clone)]
struct Glyph {
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    /// Grayscale coverage, or RGB-swizzled coverage when `subpixel` was requested.
    bitmap: Vec<u8>,
}

/// Bounded glyph cache with approximate LRU eviction. Recency is tracked by a
/// monotonic stamp; eviction only touches the oldest quarter of the map.
struct GlyphCache {
    entries: HashMap<GlyphKey, Arc<Glyph>>,
    stamps: HashMap<GlyphKey, u64>,
    clock: u64,
    hits: u64,
    misses: u64,
}

impl GlyphCache {
    fn new() -> Self {
        Self { entries: HashMap::new(), stamps: HashMap::new(), clock: 0, hits: 0, misses: 0 }
    }

    fn get_or_insert(&mut self, key: GlyphKey, make: impl FnOnce() -> Arc<Glyph>) -> Arc<Glyph> {
        if let Some(glyph) = self.entries.get(&key) {
            self.hits += 1;
            self.stamps.insert(key, self.clock);
            self.clock = self.clock.wrapping_add(1);
            return glyph.clone();
        }
        self.misses += 1;
        if self.entries.len() >= GLYPH_CACHE_CAP { self.evict(); }
        let glyph = make();
        self.entries.insert(key, glyph.clone());
        self.stamps.insert(key, self.clock);
        self.clock = self.clock.wrapping_add(1);
        glyph
    }

    fn evict(&mut self) {
        let mut oldest: Vec<(u64, GlyphKey)> =
            self.stamps.iter().map(|(&key, &stamp)| (stamp, key)).collect();
        oldest.sort_unstable_by_key(|&(stamp, _)| stamp);
        for (_, key) in oldest.into_iter().take(GLYPH_CACHE_CAP / 4) {
            self.entries.remove(&key);
            self.stamps.remove(&key);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.stamps.clear();
        self.hits = 0;
        self.misses = 0;
    }
}

struct FontSet {
    regular: Option<Font>,
    bold: Option<Font>,
    fallback_paths: Vec<Vec<PathBuf>>,
    fallback_loaded: Vec<Option<Font>>,
    fallback_tried: Vec<bool>,
    cjk_paths: Vec<PathBuf>,
    cjk_loaded: bool,
    cjk_slot: Option<u8>,
    /// Bumped whenever a face is loaded lazily so cached resolutions expire.
    generation: u32,
}

impl FontSet {
    fn load() -> Self {
        if std::env::var_os("FERRUM_FAST_METRICS").is_some() {
            return Self {
                regular: None, bold: None, fallback_paths: Vec::new(),
                fallback_loaded: Vec::new(), fallback_tried: Vec::new(),
                cjk_paths: Vec::new(), cjk_loaded: true, cjk_slot: None, generation: 0,
            };
        }
        let regular = load_font(&font_names(&[
            "DejaVuSans.ttf", "NotoSans-Regular.ttf", "LiberationSans-Regular.ttf",
            "AdwaitaSans-Regular.ttf", "FreeSans.ttf", "Arial.ttf",
        ]));
        let bold = load_font(&font_names(&[
            "DejaVuSans-Bold.ttf", "NotoSans-Bold.ttf", "LiberationSans-Bold.ttf",
            "AdwaitaSans-Bold.ttf", "FreeSansBold.ttf", "Arial-Bold.ttf",
        ]));
        // Outline-only faces that cover symbols and emoji-like pictographs
        // (Noto Color Emoji is a bitmap CBDT face and cannot be rasterised here).
        // Symbol faces are large; load them only when a glyph actually needs them.
        // Keep the lazy fallback chain short: parsing a large Nerd/Symbola
        // face for one rare glyph costs hundreds of milliseconds and tens of
        // MB. Unknown codepoints use the compact bitmap fallback instead.
        let fallback_names = [
            "NotoSansArabic-Regular.ttf", "NotoNaskhArabic-Regular.ttf",
            "NotoSansSymbols2-Regular.ttf", "NotoSansSymbols-Regular.ttf",
            "DejaVuSans.ttf",
        ];
        let fallback_paths: Vec<Vec<PathBuf>> = fallback_names.iter().map(|n| font_names(&[n])).collect();
        let fallback_loaded = vec![None; fallback_paths.len()];
        let fallback_tried = vec![false; fallback_paths.len()];
        // CJK faces are 19MB collections: remember where they are, but only
        // parse one when a character actually needs it.
        let cjk_paths = font_names(&[
            "NotoSansCJK-Regular.ttc", "NotoSansCJK-Light.ttc",
            "NotoSansCJKsc-Regular.otf", "NotoSansSC-Regular.otf",
            "NotoSerifCJK-Regular.ttc",
        ]);
        Self {
            regular, bold, fallback_paths, fallback_loaded, fallback_tried,
            cjk_paths, cjk_loaded: false, cjk_slot: None, generation: 0,
        }
    }

    fn ensure_cjk(&mut self) {
        if self.cjk_loaded { return; }
        self.cjk_loaded = true;
        // Parse one compact face of the collection lazily: only pages with
        // CJK text pay for it, and most collections share the same coverage.
        for index in 0..1 {
            let settings = FontSettings { collection_index: index, ..FontSettings::default() };
            if let Some(font) = load_font_with(&self.cjk_paths, settings) {
                let slot = 2 + self.fallback_loaded.len() as u8;
                self.fallback_paths.push(Vec::new());
                self.fallback_loaded.push(Some(font));
                self.fallback_tried.push(true);
                self.cjk_slot = Some(slot);
                font_set_changed(self);
                return;
            }
        }
    }

    fn has_ttf(&self) -> bool { self.regular.is_some() }

    fn font(&self, slot: u8) -> Option<&Font> {
        match slot {
            0 => self.regular.as_ref(),
            1 => self.bold.as_ref(),
            n => self.fallback_loaded.get(n as usize - 2).and_then(|f| f.as_ref()),
        }
    }
}

/// Invalidate every derived cache after a lazy font load: a character that
/// previously resolved to a bitmap may now have a real outline face.
fn font_set_changed(set: &mut FontSet) {
    set.generation = set.generation.wrapping_add(1);
    RESOLVE_CACHE.with(|c| c.borrow_mut().clear());
    KERN_CACHE.with(|c| c.borrow_mut().clear());
    TEXT_WIDTH_CACHE.with(|c| c.borrow_mut().clear());
}

fn font_generation() -> u32 {
    FONTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        slot.get_or_insert_with(FontSet::load).generation
    })
}

/// Drop glyph, resolution, kerning and text-width caches.
pub fn clear_caches() {
    GLYPHS.with(|c| c.borrow_mut().clear());
    RESOLVE_CACHE.with(|c| c.borrow_mut().clear());
    KERN_CACHE.with(|c| c.borrow_mut().clear());
    TEXT_WIDTH_CACHE.with(|c| c.borrow_mut().clear());
}

/// `(entries, capacity, hits, misses)` for the thread-local glyph cache.
pub fn glyph_cache_stats() -> (usize, usize, u64, u64) {
    GLYPHS.with(|c| {
        let c = c.borrow();
        (c.entries.len(), GLYPH_CACHE_CAP, c.hits, c.misses)
    })
}

/// Whether the default `Raster::text` path uses LCD subpixel coverage.
/// `FERRUM_SUBPIXEL=0|off|false` forces grayscale; otherwise it is enabled
/// only up to `SUBPIXEL_MAX_PX`.
/// Subpixel AA is opt-in (`FERRUM_SUBPIXEL=1`): the RGB-coverage blit loses
/// thin glyphs (i, u, diacritics) on dark backgrounds at several sizes, so
/// grayscale coverage is the safe default.
pub fn has_subpixel_antialiasing(size: f32) -> bool {
    let _ = size;
    match std::env::var("FERRUM_SUBPIXEL") {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        Err(_) => false,
    }
}

thread_local! {
    static FONTS: RefCell<Option<FontSet>> = const { RefCell::new(None) };
    static GLYPHS: RefCell<GlyphCache> = RefCell::new(GlyphCache::new());
}

fn font_names(names: &[&str]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(env) = std::env::var_os("FERRUM_FONT") { out.push(PathBuf::from(env)); }
    if let Some(env) = std::env::var_os("FERRUM_FONT_BOLD") { out.push(PathBuf::from(env)); }
    // Directories first: cheap and covers the usual distro layouts.
    for dir in ["/usr/share/fonts/TTF", "/usr/share/fonts/truetype/dejavu",
                "/usr/share/fonts/noto", "/usr/share/fonts/liberation",
                "/usr/share/fonts/Adwaita", "/usr/share/fonts/truetype/freefont"] {
        for name in names {
            let path = Path::new(dir).join(name);
            if path.is_file() { out.push(path); }
        }
    }
    if !out.is_empty() { return out; }
    // Fall back to a bounded walk for unusual font installations.
    let mut roots = vec![PathBuf::from("/usr/share/fonts"), PathBuf::from("/usr/local/share/fonts")];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(home.join(".fonts"));
        roots.push(home.join(".local/share/fonts"));
    }
    roots.push(PathBuf::from("/bedrock/cross/fonts"));
    for root in roots {
        for name in names {
            if let Some(path) = find_file(&root, name, 0) { out.push(path); }
        }
    }
    out
}

fn find_file(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 5 { return None; }
    let mut subdirs = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() { subdirs.push(path); continue; }
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            return Some(path);
        }
    }
    for dir in subdirs {
        if let Some(found) = find_file(&dir, name, depth + 1) { return Some(found); }
    }
    None
}

fn load_font(paths: &[PathBuf]) -> Option<Font> {
    load_font_with(paths, FontSettings::default())
}

fn load_font_with(paths: &[PathBuf], settings: FontSettings) -> Option<Font> {
    for path in paths {
        if !path.is_file() { continue; }
        if let Ok(data) = std::fs::read(path) {
            if let Ok(font) = Font::from_bytes(data, settings) { return Some(font); }
        }
    }
    None
}

fn quantize(size: f32) -> f32 {
    ((size.max(1.0) * 4.0).round() / 4.0).max(1.0)
}

fn size_key(px: f32) -> u16 { (px * 4.0).round() as u16 }

fn covers(font: &Font, ch: char) -> bool { font.chars().contains_key(&ch) }

#[derive(Clone, Copy)]
struct Resolved { slot: u8, advance: f32 }

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x3400..=0x9fff | 0xf900..=0xfaff | 0x3040..=0x30ff | 0xac00..=0xd7af
        | 0x20000..=0x2fa1f)
}

fn resolved_from(set: &FontSet, slot: u8, ch: char, px: f32) -> Resolved {
    let advance = set.font(slot).map(|f| f.metrics(ch, px).advance_width).unwrap_or(px * 0.5);
    Resolved { slot, advance }
}

fn resolve(set: &mut FontSet, ch: char, px: f32, bold: bool) -> Resolved {
    let primary = if bold && set.bold.as_ref().is_some_and(|f| covers(f, ch)) {
        1
    } else if set.regular.as_ref().is_some_and(|f| covers(f, ch)) {
        0
    } else {
        SLOT_BITMAP
    };
    if primary != SLOT_BITMAP { return resolved_from(set, primary, ch, px); }

    if is_cjk(ch) {
        set.ensure_cjk();
        if let Some(slot) = set.cjk_slot {
            if set.font(slot).is_some_and(|f| covers(f, ch)) {
                return resolved_from(set, slot, ch, px);
            }
        }
    }
    // Already-loaded faces are cheap: search all of them, not just the first
    // three, so a glyph can move to a later symbol face in a mixed run.
    for i in 0..set.fallback_loaded.len() {
        if set.fallback_loaded[i].as_ref().is_some_and(|f| covers(f, ch)) {
            return resolved_from(set, (i + 2) as u8, ch, px);
        }
    }
    // Lazily parse symbol faces only once; failures are remembered so unknown
    // codepoints do not re-read multi-megabyte files on every character.
    for i in 0..set.fallback_paths.len() {
        if set.fallback_tried[i] || set.fallback_loaded[i].is_some() { continue; }
        set.fallback_tried[i] = true;
        let font = load_font(&set.fallback_paths[i]);
        let loaded = font.is_some();
        set.fallback_loaded[i] = font;
        if loaded { font_set_changed(set); }
        if set.fallback_loaded[i].as_ref().is_some_and(|f| covers(f, ch)) {
            return resolved_from(set, (i + 2) as u8, ch, px);
        }
    }
    if let Some(scale) = bitmap_scale(ch, px) {
        return Resolved { slot: SLOT_BITMAP, advance: 6.0 * scale };
    }
    // Unknown codepoint: prefer the face's own "missing glyph" over the
    // 5x7 bitmap question mark, but keep a usable advance.
    if set.regular.as_ref().or(set.bold.as_ref()).is_some() {
        return resolved_from(set, 0, ch, px);
    }
    Resolved { slot: SLOT_BITMAP, advance: px * 0.5 }
}

fn rasterize_glyph(set: &FontSet, key: GlyphKey, px: f32) -> Arc<Glyph> {
    if let Some(font) = set.font(key.slot) {
        let (m, bitmap) = if key.subpixel {
            font.rasterize_subpixel(key.ch, px)
        } else {
            font.rasterize(key.ch, px)
        };
        return Arc::new(Glyph {
            xmin: m.xmin, ymin: m.ymin, width: m.width, height: m.height, bitmap,
        });
    }
    let scale = bitmap_scale(key.ch, px).unwrap_or_else(|| (px / 8.0).max(1.0));
    let mut glyph = bitmap_glyph(key.ch, scale);
    if key.subpixel {
        let mut swizzled = Vec::with_capacity(glyph.bitmap.len() * 3);
        for &v in &glyph.bitmap { swizzled.extend_from_slice(&[v, v, v]); }
        glyph.bitmap = swizzled;
    }
    Arc::new(glyph)
}

fn bitmap_scale(ch: char, px: f32) -> Option<f32> {
    if FONT.iter().any(|(c, _)| *c == ch) { Some((px / 8.0).max(1.0)) } else { None }
}

fn bitmap_glyph(ch: char, scale: f32) -> Glyph {
    let rows = glyph(ch);
    let w = ((5.0 * scale).ceil() as usize).max(1);
    let h = ((7.0 * scale).ceil() as usize).max(1);
    let mut bitmap = vec![0u8; w * h];
    let pixel = (scale * 0.8).ceil().max(1.0) as usize;
    for (row, bits) in rows.iter().enumerate() {
        for col in 0..5 {
            if bits & (1 << (4 - col)) == 0 { continue; }
            let px = (col as f32 * scale) as usize;
            let py = (row as f32 * scale) as usize;
            for y in py..(py + pixel).min(h) {
                for x in px..(px + pixel).min(w) { bitmap[y * w + x] = 255; }
            }
        }
    }
    Glyph { xmin: 0, ymin: 0, width: w, height: h, bitmap }
}

struct Placement { line: u16, x: f32, slot: u8, glyph: Arc<Glyph> }

struct TextShape {
    placements: Vec<Placement>,
    width: f32,
    ascent: f32,
}

// Shape text with real font metrics. When `raster` is false only widths are
// computed (used for measuring and wrapping); the pen logic is identical.
thread_local! {
    static RESOLVE_CACHE: RefCell<HashMap<(char, u16, bool, u32), Resolved>> =
        RefCell::new(HashMap::new());
    static KERN_CACHE: RefCell<HashMap<(char, char, u16, u8, u32), f32>> =
        RefCell::new(HashMap::new());
}

fn cached_resolve(set: &mut FontSet, ch: char, px: f32, bold: bool) -> Resolved {
    let key = (ch, size_key(px), bold, set.generation);
    if let Some(r) = RESOLVE_CACHE.with(|c| c.borrow().get(&key).copied()) { return r; }
    let r = resolve(set, ch, px, bold);
    RESOLVE_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= AUX_CACHE_CAP { cache.clear(); }
        cache.insert(key, r);
    });
    r
}

fn cached_kern(set: &FontSet, left: char, right: char, px: f32, slot: u8) -> f32 {
    let key = (left, right, size_key(px), slot, set.generation);
    if let Some(kern) = KERN_CACHE.with(|c| c.borrow().get(&key).copied()) { return kern; }
    let kern = set.font(slot)
        .and_then(|f| f.horizontal_kern(left, right, px))
        .unwrap_or(0.0);
    KERN_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= AUX_CACHE_CAP { cache.clear(); }
        cache.insert(key, kern);
    });
    kern
}

fn shape_text(text: &str, size: f32, bold: bool, raster: bool) -> TextShape {
    shape_text_with(text, size, bold, raster, false)
}

fn shape_text_with(text: &str, size: f32, bold: bool, raster: bool, subpixel: bool) -> TextShape {
    let px = quantize(size);
    FONTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let set = slot.get_or_insert_with(FontSet::load);
        let ascent = set.font(if bold { 1 } else { 0 })
            .or(set.regular.as_ref())
            .and_then(|f| f.horizontal_line_metrics(px))
            .map(|m| m.ascent)
            .unwrap_or(px * 0.875);
        GLYPHS.with(|cache_cell| {
            let mut cache = cache_cell.borrow_mut();
            let mut placements = Vec::new();
            let mut pen: f32 = 0.0;
            let mut width: f32 = 0.0;
            let mut line_w: f32 = 0.0;
            let mut line = 0u16;
            let mut prev: Option<(char, u8)> = None;
            for ch in text.chars() {
                match ch {
                    '\n' => {
                        width = width.max(line_w);
                        line_w = 0.0; pen = 0.0; prev = None; line += 1;
                        continue;
                    }
                    '\r' => continue,
                    '\t' => {
                        let space = cached_resolve(set, ' ', px, bold).advance;
                        pen += space * 4.0;
                        line_w = line_w.max(pen);
                        prev = None;
                        continue;
                    }
                    _ => {}
                }
                // Kerning belongs in measurement too: otherwise wrapping and
                // caret positions drift from the painted glyphs.
                let r = cached_resolve(set, ch, px, bold);
                if let Some((left, left_slot)) = prev {
                    if left_slot == r.slot {
                        pen += cached_kern(set, left, ch, px, r.slot);
                    }
                }
                if raster {
                    let key = GlyphKey {
                        ch, size_q: size_key(px), slot: r.slot, subpixel,
                    };
                    let faces: &FontSet = set;
                    let glyph = cache.get_or_insert(key, || rasterize_glyph(faces, key, px));
                    placements.push(Placement { line, x: pen, slot: r.slot, glyph });
                }
                pen += r.advance;
                line_w = line_w.max(pen);
                prev = Some((ch, r.slot));
            }
            width = width.max(line_w);
            TextShape { placements, width, ascent }
        })
    })
}

/// Drop the large CJK face after the first frame. Glyph bitmaps stay cached,
/// so an already-rendered page keeps its text while RSS returns to a low level.
pub fn release_transient_fonts() {
    FONTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let Some(set) = slot.as_mut() else { return; };
        if set.cjk_slot.take().is_none() { return; }
        set.fallback_paths.pop();
        set.fallback_loaded.pop();
        set.fallback_tried.pop();
        set.cjk_loaded = false;
        font_set_changed(set);
    });
    #[cfg(target_env = "gnu")]
    unsafe {
        unsafe extern "C" { fn malloc_trim(pad: usize) -> i32; }
        let _ = malloc_trim(0);
    }
}

pub fn trim_allocator() {
    #[cfg(target_env = "gnu")]
    unsafe {
        unsafe extern "C" { fn malloc_trim(pad: usize) -> i32; }
        let _ = malloc_trim(0);
    }
}

// Width of a text run in pixels using real font metrics, including kerning.
thread_local! {
    static TEXT_WIDTH_CACHE: RefCell<HashMap<(u64, u16, bool, u32), f32>> =
        RefCell::new(HashMap::new());
}

fn text_hash(text: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}


pub fn measure_text(text: &str, size: f32, bold: bool) -> f32 {
    let hash = text_hash(text);
    let key_size = (size * 4.0).round() as u16;
    let key = (hash, key_size, bold, font_generation());
    if let Some(width) = TEXT_WIDTH_CACHE.with(|c| c.borrow().get(&key).copied()) {
        return width;
    }
    let width = shape_text(text, size, bold, false).width;
    let key = (hash, key_size, bold, font_generation());
    TEXT_WIDTH_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= AUX_CACHE_CAP { cache.clear(); }
        cache.insert(key, width);
    });
    width
}

/// Ascent of the currently selected font at `size` (pixels above baseline).
pub fn font_ascent(size: f32) -> f32 { shape_text("", size, false, false).ascent }

/// Natural line height of the current font at `size` (ascent + descent + gap).
pub fn font_line_height(size: f32) -> f32 {
    let px = quantize(size);
    FONTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let set = slot.get_or_insert_with(FontSet::load);
        set.font(0)
            .and_then(|f| f.horizontal_line_metrics(px))
            .map(|m| m.new_line_size)
            .unwrap_or(px * 1.25)
    })
}

/// True when a TTF face with outlines was loaded from the system.
pub fn has_ttf_font() -> bool {
    FONTS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let set = slot.get_or_insert_with(FontSet::load);
        set.has_ttf()
    })
}

/// Stroke width used by the compact 16x16 Chrome-style icons.
const UI_ICON_STROKE: f32 = 1.5;

/// Signed-distance coverage of a one-pixel transition. `distance` is measured
/// from the ideal edge in pixels, with negative values inside the shape.
fn coverage_from_sd(distance: f32) -> u8 {
    if !distance.is_finite() { return 0; }
    ((0.5 - distance).clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Exact signed distance to a rounded rectangle centred at `(cx, cy)`.
fn sd_rounded_rect(
    px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, radius: f32,
) -> f32 {
    let qx = (px - cx).abs() - (hw - radius);
    let qy = (py - cy).abs() - (hh - radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// Signed distance to the ring between an outer rounded rectangle and its
/// inward offset. Used for both chrome borders and icon outlines.
fn sd_stroke_rounded_rect(
    px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, radius: f32, thickness: f32,
) -> f32 {
    let outer = sd_rounded_rect(px, py, cx, cy, hw, hh, radius);
    let half = thickness * 0.5;
    let inner_hw = (hw - half).max(0.0);
    let inner_hh = (hh - half).max(0.0);
    let inner_radius = (radius - half).max(0.0).min(inner_hw.min(inner_hh));
    let inner = sd_rounded_rect(px, py, cx, cy, inner_hw, inner_hh, inner_radius);
    outer.max(-inner)
}

/// Small per-icon coverage buffer. Overlapping strokes keep the maximum
/// coverage instead of double-blending dark seams at joints.
struct Coverage {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    data: Vec<u8>,
}

impl Coverage {
    fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        let w = (x1 - x0).max(0) as usize;
        let h = (y1 - y0).max(0) as usize;
        Self { x0, y0, w, h, data: vec![0; w * h] }
    }

    fn add(&mut self, x: i32, y: i32, coverage: u8) {
        if coverage == 0 || x < self.x0 || y < self.y0 { return; }
        let col = (x - self.x0) as usize;
        let row = (y - self.y0) as usize;
        if col >= self.w || row >= self.h { return; }
        let slot = &mut self.data[row * self.w + col];
        if coverage > *slot { *slot = coverage; }
    }

    fn blend(&self, raster: &mut Raster, color: u32) {
        for row in 0..self.h {
            for col in 0..self.w {
                let coverage = self.data[row * self.w + col];
                if coverage > 0 {
                    raster.blend_coverage(self.x0 + col as i32, self.y0 + row as i32, color, coverage);
                }
            }
        }
    }
}

fn stroke_segment_coverage(
    cov: &mut Coverage, p0: (f32, f32), p1: (f32, f32), thickness: f32,
) {
    if thickness <= 0.0 { return; }
    let half = thickness * 0.5;
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let len2 = dx * dx + dy * dy;
    let x0 = (p0.0.min(p1.0) - half - 1.0).floor() as i32;
    let x1 = (p0.0.max(p1.0) + half + 1.0).ceil() as i32;
    let y0 = (p0.1.min(p1.1) - half - 1.0).floor() as i32;
    let y1 = (p0.1.max(p1.1) + half + 1.0).ceil() as i32;
    for yy in y0..y1 {
        let py = yy as f32 + 0.5;
        for xx in x0..x1 {
            let px = xx as f32 + 0.5;
            let t = if len2 > 1e-6 {
                (((px - p0.0) * dx + (py - p0.1) * dy) / len2).clamp(0.0, 1.0)
            } else { 0.0 };
            let distance = (px - (p0.0 + t * dx)).hypot(py - (p0.1 + t * dy)) - half;
            let coverage = coverage_from_sd(distance);
            if coverage > 0 { cov.add(xx, yy, coverage); }
        }
    }
}

fn stroke_polyline_coverage(
    cov: &mut Coverage, points: &[(f32, f32)], thickness: f32, closed: bool,
) {
    if points.len() < 2 { return; }
    for pair in points.windows(2) {
        stroke_segment_coverage(cov, pair[0], pair[1], thickness);
    }
    if closed && points.len() > 2 {
        stroke_segment_coverage(cov, points[points.len() - 1], points[0], thickness);
    }
}

fn stroke_arc_coverage(
    cov: &mut Coverage, cx: f32, cy: f32, radius: f32, start: f32, end: f32, thickness: f32,
) {
    let steps = ((end - start).abs() / 0.16).ceil().max(2.0) as usize;
    let mut prev = (cx + radius * start.cos(), cy + radius * start.sin());
    for i in 1..=steps {
        let angle = start + (end - start) * i as f32 / steps as f32;
        let next = (cx + radius * angle.cos(), cy + radius * angle.sin());
        stroke_segment_coverage(cov, prev, next, thickness);
        prev = next;
    }
}

fn stroke_circle_coverage(
    cov: &mut Coverage, cx: f32, cy: f32, radius: f32, thickness: f32,
) {
    if thickness <= 0.0 { return; }
    let reach = radius + thickness * 0.5 + 1.0;
    let x0 = (cx - reach).floor() as i32;
    let x1 = (cx + reach).ceil() as i32;
    let y0 = (cy - reach).floor() as i32;
    let y1 = (cy + reach).ceil() as i32;
    for yy in y0..y1 {
        let py = yy as f32 + 0.5;
        for xx in x0..x1 {
            let px = xx as f32 + 0.5;
            let distance = ((px - cx).hypot(py - cy) - radius).abs() - thickness * 0.5;
            let coverage = coverage_from_sd(distance);
            if coverage > 0 { cov.add(xx, yy, coverage); }
        }
    }
}

fn fill_circle_coverage(cov: &mut Coverage, cx: f32, cy: f32, radius: f32) {
    if radius <= 0.0 { return; }
    let reach = radius + 1.0;
    let x0 = (cx - reach).floor() as i32;
    let x1 = (cx + reach).ceil() as i32;
    let y0 = (cy - reach).floor() as i32;
    let y1 = (cy + reach).ceil() as i32;
    for yy in y0..y1 {
        let py = yy as f32 + 0.5;
        for xx in x0..x1 {
            let px = xx as f32 + 0.5;
            let coverage = coverage_from_sd((px - cx).hypot(py - cy) - radius);
            if coverage > 0 { cov.add(xx, yy, coverage); }
        }
    }
}

fn stroke_rounded_rect_coverage(
    cov: &mut Coverage, x: f32, y: f32, w: f32, h: f32, radius: f32, thickness: f32,
) {
    if thickness <= 0.0 { return; }
    let (cx, cy) = (x + w * 0.5, y + h * 0.5);
    let hw = w * 0.5;
    let hh = h * 0.5;
    let radius = if radius.is_finite() { radius.max(0.0).min(hw.min(hh)) } else { 0.0 };
    let margin = thickness * 0.5 + 1.0;
    let x0 = (x - margin).floor() as i32;
    let x1 = (x + w + margin).ceil() as i32;
    let y0 = (y - margin).floor() as i32;
    let y1 = (y + h + margin).ceil() as i32;
    for yy in y0..y1 {
        let py = yy as f32 + 0.5;
        for xx in x0..x1 {
            let px = xx as f32 + 0.5;
            let distance = sd_stroke_rounded_rect(
                px, py, cx, cy, hw, hh, radius, thickness,
            );
            let coverage = coverage_from_sd(distance);
            if coverage > 0 { cov.add(xx, yy, coverage); }
        }
    }
}

fn point_in_polygon(x: f32, y: f32, points: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = points.len() - 1;
    for i in 0..points.len() {
        let (xi, yi) = points[i];
        let (xj, yj) = points[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn fill_polygon_coverage(cov: &mut Coverage, points: &[(f32, f32)]) {
    if points.len() < 3 { return; }
    let x0 = points.iter().map(|p| p.0.floor() as i32).min().unwrap() - 1;
    let x1 = points.iter().map(|p| p.0.ceil() as i32).max().unwrap() + 1;
    let y0 = points.iter().map(|p| p.1.floor() as i32).min().unwrap() - 1;
    let y1 = points.iter().map(|p| p.1.ceil() as i32).max().unwrap() + 1;
    for yy in y0..y1 {
        for xx in x0..x1 {
            let mut hits = 0u32;
            for sy in 0..4 {
                let py = yy as f32 + (sy as f32 + 0.5) * 0.25;
                for sx in 0..4 {
                    let px = xx as f32 + (sx as f32 + 0.5) * 0.25;
                    if point_in_polygon(px, py, points) { hits += 1; }
                }
            }
            if hits > 0 { cov.add(xx, yy, (hits * 255 / 16) as u8); }
        }
    }
}

fn star_points(cx: f32, cy: f32, outer: f32, inner: f32) -> [(f32, f32); 10] {
    let mut points = [(0.0f32, 0.0f32); 10];
    for (i, point) in points.iter_mut().enumerate() {
        let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
        let radius = if i % 2 == 0 { outer } else { inner };
        *point = (cx + radius * angle.cos(), cy + radius * angle.sin());
    }
    points
}

pub struct Raster { pub width: usize, pub height: usize, pub pixels: Vec<u8> }
impl Raster {
    pub fn new(width: usize, height: usize, background: u32) -> Self {
        let mut pixels = vec![0u8; width * height * 4];
        fill_rgba(&mut pixels, rgba(background));
        Self { width, height, pixels }
    }
    pub fn set(&mut self, x: i32, y: i32, color: u32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 { return; }
        let i = ((y as usize) * self.width + x as usize) * 4;
        let src = rgba(color);
        self.blend_pixel(i, src, src[3] as u32);
    }

    /// Source-over composite of one pixel. Kept separate from `set` so cached
    /// glyph blits and image spans can avoid per-pixel bounds checks.
    #[inline]
    fn blend_pixel(&mut self, i: usize, src: [u8; 4], alpha: u32) {
        let dst = &mut self.pixels[i..i + 4];
        if alpha == 255 {
            dst[..3].copy_from_slice(&src[..3]);
            dst[3] = 255;
            return;
        }
        let inv = 255 - alpha;
        for ch in 0..3 {
            dst[ch] = ((src[ch] as u32 * alpha + dst[ch] as u32 * inv) / 255) as u8;
        }
        dst[3] = ((255 * alpha + dst[3] as u32 * inv) / 255) as u8;
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x.saturating_add(w)).min(self.width as i32);
        let y1 = (y.saturating_add(h)).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 { return; }
        let src = rgba(color);
        for yy in y0..y1 {
            let begin = (yy as usize * self.width + x0 as usize) * 4;
            let end = (yy as usize * self.width + x1 as usize) * 4;
            if src[3] == 255 {
                fill_rgba(&mut self.pixels[begin..end], src);
            } else {
                for i in (begin..end).step_by(4) { self.blend_pixel(i, src, src[3] as u32); }
            }
        }
    }
    pub fn border(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32, thickness: i32) {
        self.rect(x, y, w, thickness, color);
        self.rect(x, y + h - thickness, w, thickness, color);
        self.rect(x, y, thickness, h, color);
        self.rect(x + w - thickness, y, thickness, h, color);
    }

    /// Composite a colour with an explicit pixel coverage (0..255). Used by
    /// the SDF and icon paths where alpha must be scaled *after* blending.
    fn blend_coverage(&mut self, x: i32, y: i32, color: u32, coverage: u8) {
        if coverage == 0 || x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let src = rgba(color);
        let alpha = (src[3] as u16 * coverage as u16 / 255) as u16;
        if alpha == 0 { return; }
        let i = ((y as usize) * self.width + x as usize) * 4;
        let dst = &mut self.pixels[i..i + 4];
        for ch in 0..3 {
            dst[ch] = ((src[ch] as u16 * alpha + dst[ch] as u16 * (255 - alpha)) / 255) as u8;
        }
        dst[3] = ((255 * alpha + dst[3] as u16 * (255 - alpha)) / 255) as u8;
    }

    /// Fill a rounded rectangle with signed-distance antialiased edges.
    /// The radius applies to all four corners and is clamped to half the
    /// smaller side; interior pixels receive full coverage.
    pub fn fill_rounded_rect(
        &mut self, x: i32, y: i32, w: i32, h: i32, radius: f32, color: u32,
    ) {
        if w <= 0 || h <= 0 || (color >> 24) == 0 { return; }
        let hw = w as f32 * 0.5;
        let hh = h as f32 * 0.5;
        let radius = if radius.is_finite() { radius.max(0.0).min(hw.min(hh)) } else { 0.0 };
        let (cx, cy) = (x as f32 + hw, y as f32 + hh);
        for yy in y..y + h {
            let py = yy as f32 + 0.5;
            for xx in x..x + w {
                let px = xx as f32 + 0.5;
                let coverage = coverage_from_sd(sd_rounded_rect(
                    px, py, cx, cy, hw, hh, radius,
                ));
                if coverage > 0 { self.blend_coverage(xx, yy, color, coverage); }
            }
        }
    }

    /// Draw a thin antialiased outline of a rounded rectangle. `thickness` is
    /// in pixels and the inner edge is offset inward by half of it.
    pub fn stroke_rounded_rect(
        &mut self, x: i32, y: i32, w: i32, h: i32, radius: f32, thickness: f32, color: u32,
    ) {
        if w <= 0 || h <= 0 || thickness <= 0.0 || !thickness.is_finite() || (color >> 24) == 0 {
            return;
        }
        let hw = w as f32 * 0.5;
        let hh = h as f32 * 0.5;
        let radius = if radius.is_finite() { radius.max(0.0).min(hw.min(hh)) } else { 0.0 };
        let (cx, cy) = (x as f32 + hw, y as f32 + hh);
        for yy in y..y + h {
            let py = yy as f32 + 0.5;
            for xx in x..x + w {
                let px = xx as f32 + 0.5;
                let distance = sd_stroke_rounded_rect(
                    px, py, cx, cy, hw, hh, radius, thickness,
                );
                let coverage = coverage_from_sd(distance);
                if coverage > 0 { self.blend_coverage(xx, yy, color, coverage); }
            }
        }
    }

    /// Fill a circle with a one-pixel signed-distance transition.
    pub fn fill_circle_aa(&mut self, cx: i32, cy: i32, r: f32, color: u32) {
        if !r.is_finite() || r <= 0.0 || (color >> 24) == 0 { return; }
        let x0 = (cx as f32 - r - 1.0).floor() as i32;
        let x1 = (cx as f32 + r + 1.0).ceil() as i32;
        let y0 = (cy as f32 - r - 1.0).floor() as i32;
        let y1 = (cy as f32 + r + 1.0).ceil() as i32;
        for yy in y0..y1 {
            let py = yy as f32 + 0.5;
            for xx in x0..x1 {
                let px = xx as f32 + 0.5;
                let coverage = coverage_from_sd((px - cx as f32).hypot(py - cy as f32) - r);
                if coverage > 0 { self.blend_coverage(xx, yy, color, coverage); }
            }
        }
    }

    /// Right-pointing navigation arrow in a 16x16 cell.
    pub fn icon_arrow_right(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        stroke_segment_coverage(&mut cov, (ox + 3.0, oy + 8.0), (ox + 13.0, oy + 8.0), UI_ICON_STROKE);
        stroke_polyline_coverage(&mut cov, &[
            (ox + 8.5, oy + 3.5), (ox + 13.0, oy + 8.0), (ox + 8.5, oy + 12.5),
        ], UI_ICON_STROKE, false);
        cov.blend(self, color);
    }

    /// Left-pointing navigation arrow in a 16x16 cell.
    pub fn icon_arrow_left(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        stroke_segment_coverage(&mut cov, (ox + 13.0, oy + 8.0), (ox + 3.0, oy + 8.0), UI_ICON_STROKE);
        stroke_polyline_coverage(&mut cov, &[
            (ox + 7.5, oy + 3.5), (ox + 3.0, oy + 8.0), (ox + 7.5, oy + 12.5),
        ], UI_ICON_STROKE, false);
        cov.blend(self, color);
    }

    /// Circular reload arrow: an arc with a gap and a two-segment head.
    pub fn icon_reload(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        let (cx, cy, radius) = (ox + 8.0, oy + 8.0, 5.2);
        let start = 0.70;
        let end = std::f32::consts::TAU - 0.70;
        stroke_arc_coverage(&mut cov, cx, cy, radius, start, end, UI_ICON_STROKE);
        let tip = (cx + radius * end.cos(), cy + radius * end.sin());
        let dir = (-end.sin(), end.cos());
        for &side in &[-1.0f32, 1.0] {
            let angle = side * 0.55;
            let rx = dir.0 * angle.cos() - dir.1 * angle.sin();
            let ry = dir.0 * angle.sin() + dir.1 * angle.cos();
            let base = (tip.0 - rx * 3.0, tip.1 - ry * 3.0);
            stroke_segment_coverage(&mut cov, base, tip, UI_ICON_STROKE);
        }
        cov.blend(self, color);
    }

    /// Diagonal cross in a 16x16 cell.
    pub fn icon_close(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        stroke_segment_coverage(&mut cov, (ox + 4.0, oy + 4.0), (ox + 12.0, oy + 12.0), UI_ICON_STROKE);
        stroke_segment_coverage(&mut cov, (ox + 12.0, oy + 4.0), (ox + 4.0, oy + 12.0), UI_ICON_STROKE);
        cov.blend(self, color);
    }

    /// Plus sign in a 16x16 cell.
    pub fn icon_plus(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        stroke_segment_coverage(&mut cov, (ox + 8.0, oy + 3.0), (ox + 8.0, oy + 13.0), UI_ICON_STROKE);
        stroke_segment_coverage(&mut cov, (ox + 3.0, oy + 8.0), (ox + 13.0, oy + 8.0), UI_ICON_STROKE);
        cov.blend(self, color);
    }

    /// Padlock: rounded body plus a half-circle shackle, in a 16x16 cell.
    pub fn icon_lock(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        stroke_rounded_rect_coverage(&mut cov, ox + 4.0, oy + 7.0, 8.0, 6.0, 1.5, UI_ICON_STROKE);
        stroke_arc_coverage(&mut cov, ox + 8.0, oy + 7.0, 3.0,
            std::f32::consts::PI, std::f32::consts::TAU, UI_ICON_STROKE);
        cov.blend(self, color);
    }

    /// Magnifying glass with a diagonal handle, in a 16x16 cell.
    pub fn icon_search(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        stroke_circle_coverage(&mut cov, ox + 7.0, oy + 7.0, 3.75, UI_ICON_STROKE);
        stroke_segment_coverage(&mut cov, (ox + 9.7, oy + 9.7), (ox + 13.0, oy + 13.0), UI_ICON_STROKE);
        cov.blend(self, color);
    }

    /// Five-point star, outlined or filled, in a 16x16 cell.
    pub fn icon_star(&mut self, x: i32, y: i32, color: u32, filled: bool) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        let points = star_points(ox + 8.0, oy + 8.3, 6.2, 2.7);
        if filled {
            fill_polygon_coverage(&mut cov, &points);
        } else {
            stroke_polyline_coverage(&mut cov, &points, UI_ICON_STROKE, true);
        }
        cov.blend(self, color);
    }

    /// Three-dot overflow menu (vertical), in a 16x16 cell.
    pub fn icon_menu_dots(&mut self, x: i32, y: i32, color: u32) {
        let mut cov = Coverage::new(x, y, x + 16, y + 16);
        let (ox, oy) = (x as f32, y as f32);
        for &cy in &[3.5f32, 8.0, 12.5] {
            fill_circle_coverage(&mut cov, ox + 8.0, oy + cy, 1.35);
        }
        cov.blend(self, color);
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        let mut x = x0; let mut y = y0;
        let dx = (x1 - x0).abs(); let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 }; let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.set(x, y, color);
            if x == x1 && y == y1 { break; }
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
        }
    }
    pub fn image(&mut self, x: i32, y: i32, img: &Image) {
        for row in 0..img.height {
            let py = y + row as i32;
            if py < 0 || py >= self.height as i32 { continue; }
            let src_row = row * img.width * 4;
            for col in 0..img.width {
                let px = x + col as i32;
                if px < 0 || px >= self.width as i32 { continue; }
                let s = src_row + col * 4;
                let p = [img.data[s], img.data[s + 1], img.data[s + 2], img.data[s + 3]];
                if p[3] == 0 { continue; }
                let i = (py as usize * self.width + px as usize) * 4;
                self.blend_pixel(i, p, p[3] as u32);
            }
        }
    }

    /// Nearest-neighbour scaling, matching `image-rendering: pixelated`.
    pub fn image_pixelated(&mut self, x: i32, y: i32, img: &Image, w: usize, h: usize) {
        if w == 0 || h == 0 || img.width == 0 || img.height == 0 { return; }
        for row in 0..h {
            let sy = (row * img.height / h).min(img.height - 1);
            for col in 0..w {
                let sx = (col * img.width / w).min(img.width - 1);
                let p = img.get(sx, sy);
                if p[3] == 0 { continue; }
                let py = y + row as i32;
                let px = x + col as i32;
                if py < 0 || py >= self.height as i32 || px < 0 || px >= self.width as i32 { continue; }
                let i = (py as usize * self.width + px as usize) * 4;
                self.blend_pixel(i, p, p[3] as u32);
            }
        }
    }

    /// Bilinear scaling for `image-rendering: auto|smooth`.
    pub fn image_smooth(&mut self, x: i32, y: i32, img: &Image, w: usize, h: usize) {
        if w == 0 || h == 0 || img.width == 0 || img.height == 0 { return; }
        let sample = |sx: i32, sy: i32| -> [u8; 4] {
            img.get(sx.clamp(0, img.width as i32 - 1) as usize,
                sy.clamp(0, img.height as i32 - 1) as usize)
        };
        for row in 0..h {
            let fy = ((row as f32 + 0.5) * img.height as f32 / h as f32 - 0.5).max(0.0);
            let y0 = fy.floor() as i32;
            let ty = fy - y0 as f32;
            for col in 0..w {
                let fx = ((col as f32 + 0.5) * img.width as f32 / w as f32 - 0.5).max(0.0);
                let x0 = fx.floor() as i32;
                let tx = fx - x0 as f32;
                let a = sample(x0, y0);
                let b = sample(x0 + 1, y0);
                let c = sample(x0, y0 + 1);
                let d = sample(x0 + 1, y0 + 1);
                let mut out = [0u8; 4];
                for ch in 0..4 {
                    let top = a[ch] as f32 * (1.0 - tx) + b[ch] as f32 * tx;
                    let bottom = c[ch] as f32 * (1.0 - tx) + d[ch] as f32 * tx;
                    out[ch] = (top * (1.0 - ty) + bottom * ty).round() as u8;
                }
                if out[3] == 0 { continue; }
                let py = y + row as i32;
                let px = x + col as i32;
                if py < 0 || py >= self.height as i32 || px < 0 || px >= self.width as i32 { continue; }
                let i = (py as usize * self.width + px as usize) * 4;
                self.blend_pixel(i, out, out[3] as u32);
            }
        }
    }

    pub fn drop_shadow(&mut self, x: i32, y: i32, w: i32, h: i32, dx: f32, dy: f32, blur: f32, color: u32) {
        let layers = 3;
        for i in 1..=layers {
            let k = i as f32 / layers as f32;
            let spread = (blur * (1.0 - k) * 0.5).round() as i32;
            let alpha = ((color >> 24) as f32 * (1.0 - k) * 0.6).round().max(1.0) as u32;
            self.rect(
                x + (dx * k).round() as i32 - spread,
                y + (dy * k).round() as i32 - spread,
                w + spread * 2, h + spread * 2,
                (color & 0x00ff_ffff) | (alpha << 24),
            );
        }
    }

    pub fn blend_region(&mut self, x: i32, y: i32, w: i32, h: i32, mode: &str, color: u32) {
        let src = rgba(color);
        for yy in y.max(0)..(y + h).min(self.height as i32) {
            for xx in x.max(0)..(x + w).min(self.width as i32) {
                let i = (yy as usize * self.width + xx as usize) * 4;
                for ch in 0..3 {
                    let dst = self.pixels[i + ch] as f32 / 255.0;
                    let s = src[ch] as f32 / 255.0;
                    let mixed = if mode == "screen" { 1.0 - (1.0 - dst) * (1.0 - s) } else { dst * s };
                    self.pixels[i + ch] = (mixed * 255.0).round() as u8;
                }
            }
        }
    }

    /// Render text rotated 90 degrees (writing-mode: vertical-rl/lr support).
    pub fn text_vertical(
        &mut self, x: i32, y: i32, text: &str, color: u32, size: f32, bold: bool, right_to_left: bool,
    ) {
        let w = self.text_width(text, size).max(1) as usize;
        let h = (size * 1.3).ceil().max(1.0) as usize;
        let mut tmp = Raster::new(w, h, 0);
        tmp.text(0, 0, text, color, size, bold);
        for row in 0..h {
            for col in 0..w {
                let i = (row * w + col) * 4;
                if tmp.pixels[i + 3] == 0 { continue; }
                let c = (tmp.pixels[i + 3] as u32) << 24 | (tmp.pixels[i] as u32) << 16
                    | (tmp.pixels[i + 1] as u32) << 8 | tmp.pixels[i + 2] as u32;
                if right_to_left {
                    self.set(x + col as i32, y + (h - 1 - row) as i32, c);
                } else {
                    self.set(x + (w - 1 - col) as i32, y + row as i32, c);
                }
            }
        }
    }

    pub fn draw_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        self.rect(x, y, w, h, color);
    }

    pub fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32, thickness: i32) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        let t = thickness.max(1);
        for i in 0..=steps {
            let x = x0 + ((x1 - x0) * i / steps);
            let y = y0 + ((y1 - y0) * i / steps);
            self.rect(x - t / 2, y - t / 2, t, t, color);
        }
    }

    pub fn draw_circle(&mut self, cx: i32, cy: i32, r: i32, color: u32) {
        self.draw_ellipse(cx, cy, r, r, color);
    }

    pub fn draw_ellipse(&mut self, cx: i32, cy: i32, rx: i32, ry: i32, color: u32) {
        if rx <= 0 || ry <= 0 { return; }
        for dy in -ry..=ry {
            let ratio = 1.0 - (dy as f32 / ry as f32).powi(2);
            if ratio <= 0.0 { continue; }
            let half = (rx as f32 * ratio.sqrt()).round() as i32;
            self.rect(cx - half, cy + dy, half * 2 + 1, 1, color);
        }
    }

    pub fn draw_polygon(&mut self, points: &[(f32, f32)], color: u32) {
        if points.len() < 3 { return; }
        let min_y = points.iter().map(|p| p.1.floor() as i32).min().unwrap();
        let max_y = points.iter().map(|p| p.1.ceil() as i32).max().unwrap();
        for y in min_y..=max_y {
            let sample = y as f32 + 0.5;
            let mut xs = Vec::new();
            for i in 0..points.len() {
                let (x0, y0) = points[i];
                let (x1, y1) = points[(i + 1) % points.len()];
                if (y0 <= sample && sample < y1) || (y1 <= sample && sample < y0) {
                    xs.push(x0 + (sample - y0) / (y1 - y0) * (x1 - x0));
                }
            }
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            for pair in xs.chunks_exact(2) {
                let x0 = pair[0].ceil() as i32;
                let x1 = pair[1].floor() as i32;
                if x1 >= x0 { self.rect(x0, y, x1 - x0 + 1, 1, color); }
            }
        }
    }

    /// Minimal path renderer: M/L/H/V/C/Q/Z, cubic and quadratic curves are
    /// flattened into short line segments.
    pub fn draw_path(&mut self, d: &str, color: u32) {
        let bytes = d.as_bytes();
        let mut i = 0;
        let mut cursor = (0.0f32, 0.0f32);
        let mut start = (0.0f32, 0.0f32);
        let mut current: Vec<(f32, f32)> = Vec::new();
        let mut command = 'M';
        let mut numbers = Vec::new();
        let read_number = |bytes: &[u8], i: &mut usize| -> Option<f32> {
            while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') { *i += 1; }
            let begin = *i;
            while *i < bytes.len() {
                let c = bytes[*i];
                if c.is_ascii_digit() || c == b'-' || c == b'+' || c == b'.' || c == b'e' || c == b'E' { *i += 1; }
                else { break; }
            }
            if begin == *i { return None; }
            std::str::from_utf8(&bytes[begin..*i]).ok()?.parse().ok()
        };
        while i < bytes.len() {
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') { i += 1; }
            if i >= bytes.len() { break; }
            if bytes[i].is_ascii_alphabetic() {
                if !numbers.is_empty() {
                    self.exec_path_command(command, &numbers, &mut cursor, &mut start, &mut current, color);
                    numbers.clear();
                }
                command = bytes[i] as char;
                i += 1;
                if command == 'Z' || command == 'z' {
                    if current.len() >= 3 { self.draw_polygon(&current, color); }
                    current.clear();
                    cursor = start;
                    continue;
                }
                continue;
            }
            if let Some(n) = read_number(bytes, &mut i) { numbers.push(n); }
            else { i += 1; }
        }
        if !numbers.is_empty() {
            self.exec_path_command(command, &numbers, &mut cursor, &mut start, &mut current, color);
        }
    }

    fn arc_points(
        &mut self, start: (f32, f32), rx: f32, ry: f32, rotation: f32,
        large: bool, sweep: bool, end: (f32, f32), path: &mut Vec<(f32, f32)>,
    ) {
        if rx.abs() < 0.001 || ry.abs() < 0.001 || start == end {
            path.push(end);
            return;
        }
        let phi = rotation.to_radians();
        let (cos, sin) = (phi.cos(), phi.sin());
        let dx = (start.0 - end.0) * 0.5;
        let dy = (start.1 - end.1) * 0.5;
        let x1 = cos * dx + sin * dy;
        let y1 = -sin * dx + cos * dy;
        let mut rx = rx.abs();
        let mut ry = ry.abs();
        let lambda = x1 * x1 / (rx * rx) + y1 * y1 / (ry * ry);
        if lambda > 1.0 {
            let scale = lambda.sqrt();
            rx *= scale;
            ry *= scale;
        }
        let numerator = (rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1).max(0.0);
        let denominator = (rx * rx * y1 * y1 + ry * ry * x1 * x1).max(0.001);
        let sign = if large == sweep { -1.0 } else { 1.0 };
        let factor = sign * (numerator / denominator).sqrt();
        let cx1 = factor * rx * y1 / ry;
        let cy1 = factor * -ry * x1 / rx;
        let cx = cos * cx1 - sin * cy1 + (start.0 + end.0) * 0.5;
        let cy = sin * cx1 + cos * cy1 + (start.1 + end.1) * 0.5;
        let theta1 = (-cy1 / ry).atan2(cx1 / rx);
        let mut delta = ((y1 - cy1) / ry).atan2((x1 - cx1) / rx) - theta1;
        delta = delta.rem_euclid(std::f32::consts::TAU);
        if !sweep { delta -= std::f32::consts::TAU; }
        for step in 1..=24 {
            let theta = theta1 + delta * step as f32 / 24.0;
            let (ct, st) = (theta.cos(), theta.sin());
            path.push((cx + rx * ct * cos - ry * st * sin,
                cy + rx * ct * sin + ry * st * cos));
        }
    }

    fn exec_path_command(
        &mut self, command: char, nums: &[f32], cursor: &mut (f32, f32),
        start: &mut (f32, f32), path: &mut Vec<(f32, f32)>, color: u32,
    ) {
        let relative = command.is_ascii_lowercase();
        match command.to_ascii_uppercase() {
            'M' => {
                if nums.len() < 2 { return; }
                if path.len() >= 3 { self.draw_polygon(path, color); }
                path.clear();
                *cursor = if relative {
                    (cursor.0 + nums[0], cursor.1 + nums[1])
                } else { (nums[0], nums[1]) };
                *start = *cursor;
                path.push(*cursor);
            }
            'L' => {
                for pair in nums.chunks_exact(2) {
                    *cursor = if relative {
                        (cursor.0 + pair[0], cursor.1 + pair[1])
                    } else { (pair[0], pair[1]) };
                    path.push(*cursor);
                }
            }
            'H' => {
                for &x in nums {
                    cursor.0 = if relative { cursor.0 + x } else { x };
                    path.push(*cursor);
                }
            }
            'V' => {
                for &y in nums {
                    cursor.1 = if relative { cursor.1 + y } else { y };
                    path.push(*cursor);
                }
            }
            'C' => {
                for seg in nums.chunks_exact(6) {
                    let p0 = *cursor;
                    let p1 = if relative { (p0.0 + seg[0], p0.1 + seg[1]) } else { (seg[0], seg[1]) };
                    let p2 = if relative { (p0.0 + seg[2], p0.1 + seg[3]) } else { (seg[2], seg[3]) };
                    let p3 = if relative { (p0.0 + seg[4], p0.1 + seg[5]) } else { (seg[4], seg[5]) };
                    for step in 1..=24 {
                        let t = step as f32 / 24.0;
                        let u = 1.0 - t;
                        let x = u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0;
                        let y = u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1;
                        path.push((x, y));
                    }
                    *cursor = p3;
                }
            }
            'Q' => {
                for seg in nums.chunks_exact(4) {
                    let p0 = *cursor;
                    let p1 = if relative { (p0.0 + seg[0], p0.1 + seg[1]) } else { (seg[0], seg[1]) };
                    let p2 = if relative { (p0.0 + seg[2], p0.1 + seg[3]) } else { (seg[2], seg[3]) };
                    for step in 1..=16 {
                        let t = step as f32 / 16.0;
                        let u = 1.0 - t;
                        let x = u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0;
                        let y = u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1;
                        path.push((x, y));
                    }
                    *cursor = p2;
                }
            }
            'A' => {
                for seg in nums.chunks_exact(7) {
                    let end = if relative {
                        (cursor.0 + seg[5], cursor.1 + seg[6])
                    } else { (seg[5], seg[6]) };
                    self.arc_points(*cursor, seg[0], seg[1], seg[2],
                        seg[3] > 0.5, seg[4] > 0.5, end, path);
                    *cursor = end;
                }
            }
            _ => {}
        }
    }

    pub fn draw_gradient(&mut self, x: i32, y: i32, w: i32, h: i32, stops: &[(f32, u32)], horizontal: bool) {
        if stops.is_empty() || w <= 0 || h <= 0 { return; }
        let length = if horizontal { w as f32 } else { h as f32 };
        let count = if horizontal { w } else { h };
        for i in 0..count {
            let t = i as f32 / length.max(1.0);
            let mut left = stops[0];
            let mut right = stops[stops.len() - 1];
            for pair in stops.windows(2) {
                if t >= pair[0].0 && t <= pair[1].0 { left = pair[0]; right = pair[1]; break; }
            }
            let span = (right.0 - left.0).max(0.001);
            let k = ((t - left.0) / span).clamp(0.0, 1.0);
            let a = rgba(left.1);
            let b = rgba(right.1);
            let channel = |j: usize| -> u8 {
                (a[j] as f32 * (1.0 - k) + b[j] as f32 * k).round() as u8
            };
            let color = (channel(3) as u32) << 24 | (channel(0) as u32) << 16
                | (channel(1) as u32) << 8 | channel(2) as u32;
            if horizontal { self.rect(x + i, y, 1, h, color); }
            else { self.rect(x, y + i, w, 1, color); }
        }
    }

    pub fn draw_radial_gradient(&mut self, x: i32, y: i32, w: i32, h: i32, stops: &[(f32, u32)]) {
        if stops.is_empty() || w <= 0 || h <= 0 { return; }
        let cx = x as f32 + w as f32 * 0.5;
        let cy = y as f32 + h as f32 * 0.5;
        let radius = (w.min(h) as f32) * 0.5;
        for yy in y..y + h {
            for xx in x..x + w {
                let t = (((xx as f32 - cx).powi(2) + (yy as f32 - cy).powi(2)).sqrt() / radius).clamp(0.0, 1.0);
                let mut left = stops[0];
                let mut right = stops[stops.len() - 1];
                for pair in stops.windows(2) {
                    if t >= pair[0].0 && t <= pair[1].0 { left = pair[0]; right = pair[1]; break; }
                }
                let k = ((t - left.0) / (right.0 - left.0).max(0.001)).clamp(0.0, 1.0);
                let a = rgba(left.1);
                let b = rgba(right.1);
                let ch = |i: usize| -> u8 { (a[i] as f32 * (1.0 - k) + b[i] as f32 * k).round() as u8 };
                let color = (ch(3) as u32) << 24 | (ch(0) as u32) << 16 | (ch(1) as u32) << 8 | ch(2) as u32;
                self.set(xx, yy, color);
            }
        }
    }

    pub fn grayscale_region(&mut self, x: i32, y: i32, w: i32, h: i32, amount: f32) {
        let k = amount.clamp(0.0, 1.0);
        for yy in y.max(0)..(y + h).min(self.height as i32) {
            for xx in x.max(0)..(x + w).min(self.width as i32) {
                let i = (yy as usize * self.width + xx as usize) * 4;
                let lum = (self.pixels[i] as f32 * 0.299
                    + self.pixels[i + 1] as f32 * 0.587
                    + self.pixels[i + 2] as f32 * 0.114).round() as u8;
                for ch in 0..3 {
                    self.pixels[i + ch] = (self.pixels[i + ch] as f32 * (1.0 - k) + lum as f32 * k).round() as u8;
                }
            }
        }
    }

    pub fn blur_region(&mut self, x: i32, y: i32, w: i32, h: i32, radius: f32) {
        let passes = radius.round().clamp(1.0, 4.0) as usize;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width as i32);
        let y1 = (y + h).min(self.height as i32);
        for _ in 0..passes {
            let snapshot = self.pixels.clone();
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let mut sum = [0u32; 4];
                    let mut count = 0u32;
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            let sx = (xx + dx).clamp(0, self.width as i32 - 1);
                            let sy = (yy + dy).clamp(0, self.height as i32 - 1);
                            let i = (sy as usize * self.width + sx as usize) * 4;
                            for ch in 0..4 { sum[ch] += snapshot[i + ch] as u32; }
                            count += 1;
                        }
                    }
                    let i = (yy as usize * self.width + xx as usize) * 4;
                    for ch in 0..4 { self.pixels[i + ch] = (sum[ch] / count) as u8; }
                }
            }
        }
    }

    pub fn clip_inset(&mut self, x: i32, y: i32, w: i32, h: i32, inset: i32, color: u32) {
        let inset = inset.max(0);
        self.rect(x, y, w, inset.min(h), color);
        self.rect(x, y + h - inset.min(h), w, inset.min(h), color);
        self.rect(x, y, inset.min(w), h, color);
        self.rect(x + w - inset.min(w), y, inset.min(w), h, color);
    }

    pub fn clip_circle(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let r = w.min(h) / 2;
        let cx = x + w / 2;
        let cy = y + h / 2;
        for yy in y..y + h {
            for xx in x..x + w {
                let dx = xx - cx;
                let dy = yy - cy;
                if dx * dx + dy * dy > r * r { self.set(xx, yy, color); }
            }
        }
    }

    pub fn mask_gradient(&mut self, x: i32, y: i32, w: i32, h: i32, stops: &[(f32, u32)], horizontal: bool) {
        if stops.is_empty() { return; }
        let length = if horizontal { w.max(1) } else { h.max(1) };
        for i in 0..length {
            let t = i as f32 / length as f32;
            let mut left = stops[0];
            let mut right = stops[stops.len() - 1];
            for pair in stops.windows(2) {
                if t >= pair[0].0 && t <= pair[1].0 { left = pair[0]; right = pair[1]; break; }
            }
            let k = ((t - left.0) / (right.0 - left.0).max(0.001)).clamp(0.0, 1.0);
            let a = ((rgba(left.1)[3] as f32 * (1.0 - k) + rgba(right.1)[3] as f32 * k) / 255.0).clamp(0.0, 1.0);
            for j in 0..if horizontal { h } else { w } {
                let (px, py) = if horizontal { (x + i, y + j) } else { (x + j, y + i) };
                if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 { continue; }
                let idx = (py as usize * self.width + px as usize) * 4;
                self.pixels[idx + 3] = (self.pixels[idx + 3] as f32 * a).round() as u8;
            }
        }
    }

    // Draw a text run. `x, y` is the top-left of the line box; glyphs are
    // placed relative to the font baseline derived from it.
    pub fn text(&mut self, x: i32, y: i32, text: &str, color: u32, size: f32, bold: bool) {
        self.text_with_aa(x, y, text, color, size, bold, has_subpixel_antialiasing(size));
    }

    /// Draw a text run with an explicit antialiasing mode. Subpixel mode uses
    /// fontdue's RGB coverage and keeps the fractional pen position so glyph
    /// edges stay sharp without column quantisation.
    pub fn text_with_aa(
        &mut self, x: i32, y: i32, text: &str, color: u32, size: f32, bold: bool, subpixel: bool,
    ) {
        let shaped = shape_text_with(text, size, bold, true, subpixel);
        let line_step = (shaped.ascent * 1.35).round().max(1.0);
        for p in shaped.placements {
            // fontdue's ymin is measured upward from the baseline, screen y grows down.
            let origin = x as f32 + p.x + p.glyph.xmin as f32;
            let (gx, phase) = if subpixel {
                let base = origin.floor();
                let mut shift = ((origin - base) * 3.0).round() as i32;
                let mut pixel = base as i32;
                if shift >= 3 { pixel += 1; shift = 0; }
                (pixel, shift as u8)
            } else {
                (origin.round() as i32, 0)
            };
            let gy = (y as f32 + p.line as f32 * line_step + shaped.ascent
                - p.glyph.ymin as f32 - p.glyph.height as f32).round() as i32;
            if subpixel {
                self.blit_subpixel(gx, gy, &p.glyph, color, 255, phase);
            } else {
                self.blit(gx, gy, &p.glyph, color, 255);
            }
            // Synthetic bold when no real bold face is available for this glyph.
            if bold && p.slot != 1 && p.slot != SLOT_BITMAP {
                if subpixel {
                    self.blit_subpixel(gx + 1, gy, &p.glyph, color, 110, phase);
                } else {
                    self.blit(gx + 1, gy, &p.glyph, color, 110);
                }
            }
        }
    }

    fn blit(&mut self, x: i32, y: i32, glyph: &Glyph, color: u32, gain: u32) {
        let src = rgba(color);
        let base_alpha = if src[3] == 0 { 255 } else { src[3] } as u32;
        for row in 0..glyph.height {
            let py = y + row as i32;
            if py < 0 || py >= self.height as i32 { continue; }
            let row_base = row * glyph.width;
            for col in 0..glyph.width {
                let coverage = glyph.bitmap[row_base + col] as u32;
                if coverage == 0 { continue; }
                let alpha = (coverage * base_alpha / 255 * gain / 255).clamp(0, 255) as u32;
                if alpha == 0 { continue; }
                let px = x + col as i32;
                if px < 0 || px >= self.width as i32 { continue; }
                let i = (py as usize * self.width + px as usize) * 4;
                self.blend_pixel(i, src, alpha);
            }
        }
    }

    /// Composite an RGB-swizzled coverage bitmap. `phase` shifts the coverage
    /// stream by 0..2 subpixels to preserve the glyph's fractional x position.
    fn blit_subpixel(
        &mut self, x: i32, y: i32, glyph: &Glyph, color: u32, gain: u32, phase: u8,
    ) {
        let stride = glyph.width * 3;
        if glyph.bitmap.len() < stride * glyph.height { return; }
        let src = rgba(color);
        let base_alpha = if src[3] == 0 { 255 } else { src[3] } as u32;
        let shift = (phase % 3) as usize;
        for row in 0..glyph.height {
            let py = y + row as i32;
            if py < 0 || py >= self.height as i32 { continue; }
            let row_base = row * stride;
            let row_end = row_base + stride;
            for col in 0..glyph.width {
                let px = x + col as i32;
                if px < 0 || px >= self.width as i32 { continue; }
                let source = row_base + col * 3 + shift;
                let mut coverage = [0u8; 3];
                for channel in 0..3 {
                    let index = source + channel;
                    if index < row_end { coverage[channel] = glyph.bitmap[index]; }
                }
                if coverage == [0, 0, 0] { continue; }
                let index = (py as usize * self.width + px as usize) * 4;
                for channel in 0..3 {
                    let alpha = (coverage[channel] as u32 * base_alpha * gain / 65_025) as u8;
                    if alpha == 0 { continue; }
                    let dst = self.pixels[index + channel] as u32;
                    self.pixels[index + channel] =
                        ((src[channel] as u32 * alpha as u32 + dst * (255 - alpha as u32)) / 255) as u8;
                }
                let avg = ((coverage[0] as u16 + coverage[1] as u16 + coverage[2] as u16) / 3) as u32;
                let alpha = (avg * base_alpha * gain / 65_025) as u8;
                if alpha > 0 {
                    let dst = self.pixels[index + 3] as u32;
                    self.pixels[index + 3] =
                        ((255 * alpha as u32 + dst * (255 - alpha as u32)) / 255) as u8;
                }
            }
        }
    }

    pub fn text_width(&self, text: &str, size: f32) -> i32 {
        measure_text(text, size, false).ceil() as i32
    }

    /// Width with an explicit style (bold faces have different advances).
    pub fn text_width_styled(&self, text: &str, size: f32, bold: bool) -> i32 {
        measure_text(text, size, bold).ceil() as i32
    }

    pub fn to_image(&self) -> Image {
        let mut img = Image::new(self.width, self.height);
        img.data.copy_from_slice(&self.pixels);
        img
    }
    pub fn save_png(&self, path: &str) -> std::io::Result<()> { std::fs::write(path, encode_png(&self.to_image())) }
}

// ---------------------------------------------------------------------------
// Filter stack, GPU-ready display list and recorded canvas 2D
// ---------------------------------------------------------------------------

/// CSS `mix-blend-mode` values. Parsing is tolerant of hyphens, underscores
/// and case so a computed CSS string can be passed straight through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendMode {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl BlendMode {
    pub fn parse(value: &str) -> Self {
        let key: String = value.chars()
            .filter(|c| !matches!(c, '-' | '_' | ' '))
            .flat_map(|c| c.to_lowercase())
            .collect();
        match key.as_str() {
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "colordodge" | "dodge" => Self::ColorDodge,
            "colorburn" | "burn" => Self::ColorBurn,
            "hardlight" => Self::HardLight,
            "softlight" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            _ => Self::Normal,
        }
    }
}

fn blend_separable(mode: BlendMode, dst: f32, src: f32) -> f32 {
    match mode {
        BlendMode::Multiply => dst * src,
        BlendMode::Screen => dst + src - dst * src,
        BlendMode::Overlay | BlendMode::HardLight => {
            if src < 0.5 { 2.0 * dst * src } else { 1.0 - 2.0 * (1.0 - dst) * (1.0 - src) }
        }
        BlendMode::Darken => dst.min(src),
        BlendMode::Lighten => dst.max(src),
        BlendMode::ColorDodge => {
            if src >= 1.0 { 1.0 } else { (dst / (1.0 - src)).min(1.0) }
        }
        BlendMode::ColorBurn => {
            if src <= 0.0 { 0.0 } else { (1.0 - (1.0 - dst) / src).max(0.0) }
        }
        BlendMode::SoftLight => {
            let d = if dst <= 0.25 { ((16.0 * dst - 12.0) * dst + 4.0) * dst } else { dst.sqrt() };
            if src <= 0.5 {
                dst - (1.0 - 2.0 * src) * dst * (1.0 - dst)
            } else {
                dst + (2.0 * src - 1.0) * (d - dst)
            }
        }
        BlendMode::Difference => (dst - src).abs(),
        BlendMode::Exclusion => dst + src - 2.0 * dst * src,
        BlendMode::Normal | BlendMode::Hue | BlendMode::Saturation
        | BlendMode::Color | BlendMode::Luminosity => src,
    }
}

fn rgb_to_hsl(rgb: [f32; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    if (max - min).abs() < 1e-6 { return (0.0, 0.0, l); }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    if s <= 0.0 { return [l, l, l]; }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| -> f32 {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 { p + (q - p) * 6.0 * t }
        else if t < 0.5 { q }
        else if t < 2.0 / 3.0 { p + (q - p) * (2.0 / 3.0 - t) * 6.0 }
        else { p }
    };
    [hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0)]
}

/// Blend two premultiplied-independent RGBA pixels using CSS compositing.
fn blend_pixels(mode: BlendMode, dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    let d = [dst[0] as f32 / 255.0, dst[1] as f32 / 255.0, dst[2] as f32 / 255.0];
    let s = [src[0] as f32 / 255.0, src[1] as f32 / 255.0, src[2] as f32 / 255.0];
    let mixed = match mode {
        BlendMode::Hue | BlendMode::Saturation | BlendMode::Color | BlendMode::Luminosity => {
            let (dh, ds, dl) = rgb_to_hsl(d);
            let (sh, ss, sl) = rgb_to_hsl(s);
            let (h, sat, l) = match mode {
                BlendMode::Hue => (sh, ds, dl),
                BlendMode::Saturation => (dh, ss, dl),
                BlendMode::Color => (sh, ss, dl),
                _ => (dh, ds, sl),
            };
            hsl_to_rgb(h, sat, l)
        }
        _ => [
            blend_separable(mode, d[0], s[0]),
            blend_separable(mode, d[1], s[1]),
            blend_separable(mode, d[2], s[2]),
        ],
    };
    let sa = src[3] as f32 / 255.0;
    let da = dst[3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 { return [0; 4]; }
    let out = |i: usize| -> u8 {
        ((mixed[i] * sa + d[i] * da * (1.0 - sa)) / out_a * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [out(0), out(1), out(2), (out_a * 255.0).round() as u8]
}

/// A CSS-style filter applied to a rectangular region or to a composited layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Filter {
    Blur { radius: f32 },
    DropShadow { dx: f32, dy: f32, blur: f32, color: u32 },
    /// Backdrop blur plus a translucent tint, as used by glass panels.
    BackdropFilter { blur: f32, tint: u32 },
    Blend { mode: BlendMode, color: u32 },
}

/// Antialiasing mode recorded for a text command. `Auto` follows the runtime
/// subpixel switch; the other two are explicit for GPU backends and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAA { Auto, Grayscale, Lcd }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageMode { Nearest, Smooth }

impl Raster {
    /// Copy a rectangle into an independent raster, preserving alpha.
    pub fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Raster {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x.saturating_add(w)).min(self.width as i32);
        let y1 = (y.saturating_add(h)).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 { return Raster::new(1, 1, 0); }
        let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let mut out = Raster::new(bw, bh, 0);
        for row in 0..bh {
            let src = ((y0 as usize + row) * self.width + x0 as usize) * 4;
            let dst = row * bw * 4;
            out.pixels[dst..dst + bw * 4].copy_from_slice(&self.pixels[src..src + bw * 4]);
        }
        out
    }

    /// Separable box blur, three passes approximate a Gaussian. Radius is
    /// capped so a hostile CSS value cannot turn one filter into a full-surface
    /// convolution.
    pub fn blur_region_fast(&mut self, x: i32, y: i32, w: i32, h: i32, radius: f32) {
        let r = radius.round().clamp(1.0, 16.0) as usize;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x.saturating_add(w)).min(self.width as i32);
        let y1 = (y.saturating_add(h)).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 { return; }
        let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let area = bw * bh;
        let mut src = vec![0u8; area * 4];
        let mut tmp = vec![0u8; area * 4];
        let window = (2 * r + 1) as u32;
        for _ in 0..3 {
            for row in 0..bh {
                let s = ((y0 as usize + row) * self.width + x0 as usize) * 4;
                let d = row * bw * 4;
                src[d..d + bw * 4].copy_from_slice(&self.pixels[s..s + bw * 4]);
            }
            for row in 0..bh {
                let base = row * bw * 4;
                for col in 0..bw {
                    let mut sum = [0u32; 4];
                    for k in -(r as i32)..=r as i32 {
                        let sx = (col as i32 + k).clamp(0, bw as i32 - 1) as usize;
                        let si = base + sx * 4;
                        for ch in 0..4 { sum[ch] += src[si + ch] as u32; }
                    }
                    let di = base + col * 4;
                    for ch in 0..4 { tmp[di + ch] = (sum[ch] / window) as u8; }
                }
            }
            for col in 0..bw {
                for row in 0..bh {
                    let mut sum = [0u32; 4];
                    for k in -(r as i32)..=r as i32 {
                        let sy = (row as i32 + k).clamp(0, bh as i32 - 1) as usize;
                        let si = sy * bw * 4 + col * 4;
                        for ch in 0..4 { sum[ch] += tmp[si + ch] as u32; }
                    }
                    let di = ((y0 as usize + row) * self.width + x0 as usize + col) * 4;
                    for ch in 0..4 { self.pixels[di + ch] = (sum[ch] / window) as u8; }
                }
            }
        }
    }

    /// Blend mode variant of `blend_region`. Keeps the older string API for
    /// callers that already pass computed CSS values.
    pub fn blend_region_mode(&mut self, x: i32, y: i32, w: i32, h: i32, mode: BlendMode, color: u32) {
        let src = rgba(color);
        for yy in y.max(0)..(y.saturating_add(h)).min(self.height as i32) {
            for xx in x.max(0)..(x.saturating_add(w)).min(self.width as i32) {
                let i = (yy as usize * self.width + xx as usize) * 4;
                let dst = [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]];
                let out = blend_pixels(mode, dst, src);
                self.pixels[i..i + 4].copy_from_slice(&out);
            }
        }
    }

    /// Composite a previously copied layer using a CSS blend mode.
    pub fn composite_layer(&mut self, x: i32, y: i32, layer: &Raster, mode: BlendMode) {
        for row in 0..layer.height {
            let py = y + row as i32;
            if py < 0 || py >= self.height as i32 { continue; }
            for col in 0..layer.width {
                let px = x + col as i32;
                if px < 0 || px >= self.width as i32 { continue; }
                let si = (row * layer.width + col) * 4;
                let src = [layer.pixels[si], layer.pixels[si + 1], layer.pixels[si + 2], layer.pixels[si + 3]];
                if src[3] == 0 { continue; }
                let di = (py as usize * self.width + px as usize) * 4;
                let dst = [self.pixels[di], self.pixels[di + 1], self.pixels[di + 2], self.pixels[di + 3]];
                self.pixels[di..di + 4].copy_from_slice(&blend_pixels(mode, dst, src));
            }
        }
    }

    /// Apply one filter to a region. Drop shadows use the region's alpha as
    /// the mask, so they work on transparent layers as well as opaque frames.
    pub fn apply_filter(&mut self, x: i32, y: i32, w: i32, h: i32, filter: &Filter) {
        match *filter {
            Filter::Blur { radius } => self.blur_region_fast(x, y, w, h, radius),
            Filter::BackdropFilter { blur, tint } => {
                self.blur_region_fast(x, y, w, h, blur);
                if tint != 0 { self.blend_region_mode(x, y, w, h, BlendMode::Normal, tint); }
            }
            Filter::Blend { mode, color } => self.blend_region_mode(x, y, w, h, mode, color),
            Filter::DropShadow { dx, dy, blur, color } => {
                let layer = self.crop(x, y, w, h);
                if layer.width <= 1 || layer.height <= 1 { return; }
                let (mw, mh) = (layer.width, layer.height);
                let mut mask = vec![0u8; mw * mh];
                for i in 0..mw * mh { mask[i] = layer.pixels[i * 4 + 3]; }
                blur_alpha_mask(&mut mask, mw, mh, blur);
                let c = rgba(color);
                let ox = dx.round() as i32;
                let oy = dy.round() as i32;
                for row in 0..mh {
                    let py = y + row as i32 + oy;
                    if py < 0 || py >= self.height as i32 { continue; }
                    for col in 0..mw {
                        let cov = mask[row * mw + col] as u32;
                        if cov == 0 { continue; }
                        let px = x + col as i32 + ox;
                        if px < 0 || px >= self.width as i32 { continue; }
                        let alpha = (cov * c[3] as u32 / 255).min(255);
                        if alpha == 0 { continue; }
                        let i = (py as usize * self.width + px as usize) * 4;
                        self.blend_pixel(i, c, alpha);
                    }
                }
                self.composite_layer(x, y, &layer, BlendMode::Normal);
            }
        }
    }

    pub fn apply_filters(&mut self, x: i32, y: i32, w: i32, h: i32, filters: &[Filter]) {
        for filter in filters { self.apply_filter(x, y, w, h, filter); }
    }
}

/// Blur a single-channel alpha coverage buffer.
fn blur_alpha_mask(mask: &mut [u8], w: usize, h: usize, radius: f32) {
    let r = radius.round().clamp(1.0, 16.0) as usize;
    let window = (2 * r + 1) as u32;
    let mut tmp = vec![0u8; mask.len()];
    let src = mask.to_vec();
    for row in 0..h {
        for col in 0..w {
            let mut sum = 0u32;
            for k in -(r as i32)..=r as i32 {
                let sx = (col as i32 + k).clamp(0, w as i32 - 1) as usize;
                sum += src[row * w + sx] as u32;
            }
            tmp[row * w + col] = (sum / window) as u8;
        }
    }
    for col in 0..w {
        for row in 0..h {
            let mut sum = 0u32;
            for k in -(r as i32)..=r as i32 {
                let sy = (row as i32 + k).clamp(0, h as i32 - 1) as usize;
                sum += tmp[sy * w + col] as u32;
            }
            mask[row * w + col] = (sum / window) as u8;
        }
    }
}

/// Opaque handle for an image referenced by a display-list command. Keeping
/// handles instead of pointers makes the list serialisable to a GPU backend.
pub type ResourceId = u32;

#[derive(Clone, Debug)]
pub struct ResourceTable {
    next: ResourceId,
    images: HashMap<ResourceId, Arc<Image>>,
}

impl Default for ResourceTable {
    fn default() -> Self { Self::new() }
}

impl ResourceTable {
    pub fn new() -> Self { Self { next: 1, images: HashMap::new() } }
    pub fn bind_image(&mut self, image: Image) -> ResourceId {
        self.bind_image_arc(Arc::new(image))
    }
    pub fn bind_image_arc(&mut self, image: Arc<Image>) -> ResourceId {
        let id = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        self.images.insert(id, image);
        id
    }
    pub fn image(&self, id: ResourceId) -> Option<&Image> {
        self.images.get(&id).map(|img| img.as_ref())
    }
    pub fn len(&self) -> usize { self.images.len() }
    pub fn is_empty(&self) -> bool { self.images.is_empty() }
}

/// One retained drawing operation. Commands own their data and carry only
/// resource handles, so the same list can be replayed by the software
/// rasteriser or translated into GPU draws.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawCommand {
    Rect { x: i32, y: i32, w: i32, h: i32, radius: f32, color: u32 },
    StrokeRect { x: i32, y: i32, w: i32, h: i32, radius: f32, thickness: f32, color: u32 },
    Circle { cx: i32, cy: i32, r: f32, color: u32 },
    Polygon { points: Vec<(f32, f32)>, closed: bool, fill: bool, width: f32, color: u32 },
    Path { d: String, color: u32 },
    Text { x: i32, y: i32, text: String, size: f32, bold: bool, color: u32, aa: TextAA },
    Image { x: i32, y: i32, w: usize, h: usize, resource: ResourceId, mode: ImageMode },
    Filter { x: i32, y: i32, w: i32, h: i32, filters: Vec<Filter> },
    /// GPU state markers; the software rasteriser has no clip state.
    Save,
    Restore,
}

impl DrawCommand {
    pub fn replay(&self, raster: &mut Raster, resources: &ResourceTable) {
        match self {
            Self::Rect { x, y, w, h, radius, color } => {
                if *radius > 0.0 {
                    raster.fill_rounded_rect(*x, *y, *w, *h, *radius, *color);
                } else {
                    raster.rect(*x, *y, *w, *h, *color);
                }
            }
            Self::StrokeRect { x, y, w, h, radius, thickness, color } => {
                if *radius > 0.0 {
                    raster.stroke_rounded_rect(*x, *y, *w, *h, *radius, *thickness, *color);
                } else if *thickness > 0.0 {
                    let t = thickness.ceil() as i32;
                    raster.border(*x, *y, *w, *h, *color, t);
                }
            }
            Self::Circle { cx, cy, r, color } => raster.fill_circle_aa(*cx, *cy, *r, *color),
            Self::Polygon { points, closed, fill, width, color } => {
                if *fill {
                    if *closed { raster.draw_polygon(points, *color); }
                } else if points.len() >= 2 {
                    let t = width.max(1.0).ceil() as i32;
                    for pair in points.windows(2) {
                        raster.draw_line(pair[0].0 as i32, pair[0].1 as i32,
                            pair[1].0 as i32, pair[1].1 as i32, *color, t);
                    }
                    if *closed {
                        let last = points[points.len() - 1];
                        raster.draw_line(last.0 as i32, last.1 as i32,
                            points[0].0 as i32, points[0].1 as i32, *color, t);
                    }
                }
            }
            Self::Path { d, color } => raster.draw_path(d, *color),
            Self::Text { x, y, text, size, bold, color, aa } => {
                let subpixel = match aa {
                    TextAA::Auto => has_subpixel_antialiasing(*size),
                    TextAA::Grayscale => false,
                    TextAA::Lcd => true,
                };
                raster.text_with_aa(*x, *y, text, *color, *size, *bold, subpixel);
            }
            Self::Image { x, y, w, h, resource, mode } => {
                if let Some(img) = resources.image(*resource) {
                    if *mode == ImageMode::Nearest {
                        raster.image_pixelated(*x, *y, img, *w, *h);
                    } else {
                        raster.image_smooth(*x, *y, img, *w, *h);
                    }
                }
            }
            Self::Filter { x, y, w, h, filters } => raster.apply_filters(*x, *y, *w, *h, filters),
            Self::Save | Self::Restore => {}
        }
    }
}

/// Retained display list with bound resources.
#[derive(Clone, Debug)]
pub struct CommandBuffer {
    commands: Vec<DrawCommand>,
    resources: ResourceTable,
}

impl Default for CommandBuffer {
    fn default() -> Self { Self::new() }
}

impl CommandBuffer {
    pub fn new() -> Self { Self { commands: Vec::new(), resources: ResourceTable::new() } }
    pub fn push(&mut self, command: DrawCommand) { self.commands.push(command); }
    pub fn extend(&mut self, commands: impl IntoIterator<Item = DrawCommand>) {
        self.commands.extend(commands);
    }
    pub fn len(&self) -> usize { self.commands.len() }
    pub fn is_empty(&self) -> bool { self.commands.is_empty() }
    pub fn clear(&mut self) { self.commands.clear(); }
    pub fn commands(&self) -> &[DrawCommand] { &self.commands }
    pub fn resources(&self) -> &ResourceTable { &self.resources }
    pub fn resources_mut(&mut self) -> &mut ResourceTable { &mut self.resources }

    pub fn text(&mut self, x: i32, y: i32, text: impl Into<String>, color: u32,
                size: f32, bold: bool, aa: TextAA) {
        self.push(DrawCommand::Text {
            x, y, text: text.into(), size, bold, color, aa,
        });
    }

    /// Replay into a software surface. A GPU backend consumes `commands()`
    /// instead and uploads `resources()` once per frame.
    pub fn replay(&self, raster: &mut Raster) {
        for command in &self.commands { command.replay(raster, &self.resources); }
    }

    /// Rough upload budget in bytes, useful for frame accounting.
    pub fn estimated_gpu_bytes(&self) -> usize {
        self.commands.iter().map(|c| match c {
            DrawCommand::Text { text, .. } => 64 + text.len(),
            DrawCommand::Path { d, .. } => 32 + d.len(),
            DrawCommand::Polygon { points, .. } => 32 + points.len() * 8,
            DrawCommand::Image { .. } => 32,
            DrawCommand::Filter { filters, .. } => 32 + filters.len() * 24,
            _ => 32,
        }).sum()
    }
}

#[derive(Clone, Debug)]
struct CanvasState {
    fill: u32,
    stroke: u32,
    line_width: f32,
    font_size: f32,
    bold: bool,
    aa: TextAA,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self { fill: 0xff00_0000, stroke: 0xff00_0000, line_width: 1.0,
               font_size: 16.0, bold: false, aa: TextAA::Auto }
    }
}

/// Canvas 2D recorder. Path commands are flattened while recording, so the
/// resulting `CommandBuffer` is a plain retained display list with no borrows
/// into caller memory.
#[derive(Clone, Debug, Default)]
pub struct Canvas2D {
    width: usize,
    height: usize,
    background: u32,
    commands: Vec<DrawCommand>,
    resources: ResourceTable,
    state: CanvasState,
    stack: Vec<CanvasState>,
    subpaths: Vec<Vec<(f32, f32)>>,
    current: Vec<(f32, f32)>,
}

impl Canvas2D {
    pub fn new(width: usize, height: usize, background: u32) -> Self {
        Self {
            width, height, background,
            commands: Vec::new(), resources: ResourceTable::new(),
            state: CanvasState::default(), stack: Vec::new(),
            subpaths: Vec::new(), current: Vec::new(),
        }
    }
    pub fn set_fill_style(&mut self, color: u32) { self.state.fill = color; }
    pub fn set_stroke_style(&mut self, color: u32) { self.state.stroke = color; }
    pub fn set_line_width(&mut self, width: f32) { self.state.line_width = width.max(0.5); }
    pub fn set_font(&mut self, size: f32, bold: bool) {
        self.state.font_size = size.max(1.0);
        self.state.bold = bold;
    }
    pub fn set_text_aa(&mut self, aa: TextAA) { self.state.aa = aa; }
    pub fn save(&mut self) { self.stack.push(self.state.clone()); }
    pub fn restore(&mut self) {
        if let Some(state) = self.stack.pop() { self.state = state; }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.commands.push(DrawCommand::Rect { x, y, w, h, radius: 0.0, color: self.state.fill });
    }
    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.commands.push(DrawCommand::StrokeRect {
            x, y, w, h, radius: 0.0, thickness: self.state.line_width, color: self.state.stroke,
        });
    }
    pub fn clear_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.commands.push(DrawCommand::Rect { x, y, w, h, radius: 0.0, color: self.background });
    }

    pub fn begin_path(&mut self) {
        self.subpaths.clear();
        self.current.clear();
    }
    pub fn move_to(&mut self, x: f32, y: f32) {
        self.finish_subpath(false);
        self.current.push((x, y));
    }
    pub fn line_to(&mut self, x: f32, y: f32) {
        if self.current.is_empty() { self.move_to(x, y); }
        else { self.current.push((x, y)); }
    }
    pub fn quadratic_curve_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let p0 = *self.current.last().unwrap_or(&(cx, cy));
        for i in 1..=8 {
            let t = i as f32 / 8.0;
            let u = 1.0 - t;
            self.current.push((u * u * p0.0 + 2.0 * u * t * cx + t * t * x,
                               u * u * p0.1 + 2.0 * u * t * cy + t * t * y));
        }
    }
    pub fn bezier_curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let p0 = *self.current.last().unwrap_or(&(c1x, c1y));
        for i in 1..=12 {
            let t = i as f32 / 12.0;
            let u = 1.0 - t;
            self.current.push((u * u * u * p0.0 + 3.0 * u * u * t * c1x
                                   + 3.0 * u * t * t * c2x + t * t * t * x,
                               u * u * u * p0.1 + 3.0 * u * u * t * c1y
                                   + 3.0 * u * t * t * c2y + t * t * t * y));
        }
    }
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, start: f32, end: f32, ccw: bool) {
        let delta = if ccw {
            -((end - start).abs().min(std::f32::consts::TAU))
        } else {
            (end - start).abs().min(std::f32::consts::TAU)
        };
        let first = (cx + r * start.cos(), cy + r * start.sin());
        if self.current.is_empty() { self.current.push(first); }
        let steps = (delta.abs() / 0.2).ceil().max(2.0) as usize;
        for i in 1..=steps {
            let a = start + delta * i as f32 / steps as f32;
            self.current.push((cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    pub fn close_path(&mut self) { self.finish_subpath(true); }

    fn finish_subpath(&mut self, close: bool) {
        if self.current.is_empty() { return; }
        if close && self.current.len() > 1 {
            let first = self.current[0];
            self.current.push(first);
        }
        self.subpaths.push(std::mem::take(&mut self.current));
    }

    pub fn fill(&mut self) {
        self.finish_subpath(true);
        let color = self.state.fill;
        for points in self.subpaths.drain(..) {
            if points.len() >= 3 {
                self.commands.push(DrawCommand::Polygon {
                    points, closed: true, fill: true, width: 0.0, color,
                });
            }
        }
    }
    pub fn stroke(&mut self) {
        self.finish_subpath(false);
        let color = self.state.stroke;
        let width = self.state.line_width;
        for points in self.subpaths.drain(..) {
            if points.len() >= 2 {
                self.commands.push(DrawCommand::Polygon {
                    points, closed: false, fill: false, width, color,
                });
            }
        }
    }

    pub fn fill_text(&mut self, x: i32, y: i32, text: impl Into<String>) {
        self.commands.push(DrawCommand::Text {
            x, y, text: text.into(), size: self.state.font_size,
            bold: self.state.bold, color: self.state.fill, aa: self.state.aa,
        });
    }

    pub fn draw_image(&mut self, x: i32, y: i32, image: Image) {
        let (w, h) = (image.width, image.height);
        let id = self.resources.bind_image(image);
        self.commands.push(DrawCommand::Image {
            x, y, w, h, resource: id, mode: ImageMode::Nearest,
        });
    }
    pub fn draw_image_scaled(&mut self, x: i32, y: i32, image: Image, w: usize, h: usize, mode: ImageMode) {
        let id = self.resources.bind_image(image);
        self.commands.push(DrawCommand::Image { x, y, w, h, resource: id, mode });
    }
    pub fn apply_filter(&mut self, x: i32, y: i32, w: i32, h: i32, filters: impl Into<Vec<Filter>>) {
        self.commands.push(DrawCommand::Filter { x, y, w, h, filters: filters.into() });
    }

    pub fn command_buffer(&self) -> CommandBuffer {
        CommandBuffer { commands: self.commands.clone(), resources: self.resources.clone() }
    }
    pub fn into_command_buffer(self) -> CommandBuffer {
        CommandBuffer { commands: self.commands, resources: self.resources }
    }
    pub fn command_count(&self) -> usize { self.commands.len() }
    pub fn rasterize(&self) -> Raster {
        let mut raster = Raster::new(self.width, self.height, self.background);
        self.command_buffer().replay(&mut raster);
        raster
    }
}

// 5x7 bitmap font. Each byte is one scanline, bit 4 is the leftmost pixel.
const FONT: &[(char, [u8; 7])] = &[
    (' ', [0;7]), ('!', [0,0,4,4,4,0,4]), ('"', [10,10,0,0,0,0,0]),
    ('#', [10,10,31,10,31,10,10]), ('$', [4,15,20,14,5,30,4]), ('%', [24,25,2,4,8,19,3]),
    ('&', [12,18,20,8,21,18,13]), ('\'', [4,4,0,0,0,0,0]), ('(', [2,4,8,8,8,4,2]),
    (')', [8,4,2,2,2,4,8]), ('*', [0,4,21,14,21,4,0]), ('+', [0,4,4,31,4,4,0]),
    (',', [0,0,0,0,4,4,8]), ('-', [0,0,0,31,0,0,0]), ('.', [0,0,0,0,0,4,4]),
    ('/', [1,1,2,4,8,16,16]), ('0', [14,17,19,21,25,17,14]), ('1', [4,12,4,4,4,4,14]),
    ('2', [14,17,1,2,4,8,31]), ('3', [30,1,1,14,1,1,30]), ('4', [2,6,10,18,31,2,2]),
    ('5', [31,16,16,30,1,1,30]), ('6', [14,16,16,30,17,17,14]), ('7', [31,1,2,4,8,8,8]),
    ('8', [14,17,17,14,17,17,14]), ('9', [14,17,17,15,1,1,14]), (':', [0,4,4,0,4,4,0]),
    (';', [0,4,4,0,4,4,8]), ('<', [2,4,8,16,8,4,2]), ('=', [0,0,31,0,31,0,0]),
    ('>', [8,4,2,1,2,4,8]), ('?', [14,17,1,2,4,0,4]), ('@', [14,17,1,13,21,21,14]),
    ('A', [14,17,17,31,17,17,17]), ('B', [30,17,17,30,17,17,30]), ('C', [14,17,16,16,16,17,14]),
    ('D', [30,17,17,17,17,17,30]), ('E', [31,16,16,30,16,16,31]), ('F', [31,16,16,30,16,16,16]),
    ('G', [14,17,16,19,17,17,15]), ('H', [17,17,17,31,17,17,17]), ('I', [14,4,4,4,4,4,14]),
    ('J', [7,2,2,2,2,18,12]), ('K', [17,18,20,24,20,18,17]), ('L', [16,16,16,16,16,16,31]),
    ('M', [17,27,21,21,17,17,17]), ('N', [17,25,21,19,17,17,17]), ('O', [14,17,17,17,17,17,14]),
    ('P', [30,17,17,30,16,16,16]), ('Q', [14,17,17,17,21,18,13]), ('R', [30,17,17,30,20,18,17]),
    ('S', [15,16,16,14,1,1,30]), ('T', [31,4,4,4,4,4,4]), ('U', [17,17,17,17,17,17,14]),
    ('V', [17,17,17,17,17,10,4]), ('W', [17,17,17,21,21,27,17]), ('X', [17,17,10,4,10,17,17]),
    ('Y', [17,17,10,4,4,4,4]), ('Z', [31,1,2,4,8,16,31]), ('[', [14,8,8,8,8,8,14]),
    ('\\', [16,8,8,4,2,2,1]), (']', [14,2,2,2,2,2,14]), ('^', [4,10,17,0,0,0,0]),
    ('_', [0,0,0,0,0,0,31]), ('`', [4,2,0,0,0,0,0]),
    ('a', [0,0,14,1,15,17,15]), ('b', [16,16,30,17,17,17,30]), ('c', [0,0,15,16,16,16,15]),
    ('d', [1,1,15,17,17,17,15]), ('e', [0,0,14,17,31,16,15]), ('f', [6,9,8,31,8,8,8]),
    ('g', [0,15,17,17,15,1,14]), ('h', [16,16,30,17,17,17,17]), ('i', [4,0,12,4,4,4,14]),
    ('j', [2,0,6,2,2,18,12]), ('k', [16,16,18,20,24,20,18]), ('l', [12,4,4,4,4,4,14]),
    ('m', [0,0,26,21,21,21,21]), ('n', [0,0,30,17,17,17,17]), ('o', [0,0,14,17,17,17,14]),
    ('p', [0,30,17,17,30,16,16]), ('q', [0,15,17,17,15,1,1]), ('r', [0,0,22,25,16,16,16]),
    ('s', [0,0,15,16,14,1,30]), ('t', [8,8,31,8,8,9,6]), ('u', [0,0,17,17,17,19,13]),
    ('v', [0,0,17,17,17,10,4]), ('w', [0,0,17,17,21,27,17]), ('x', [0,0,17,10,4,10,17]),
    ('y', [0,17,17,15,1,1,14]), ('z', [0,0,31,2,4,8,31]), ('{', [2,4,4,8,4,4,2]),
    ('|', [4,4,4,4,4,4,4]), ('}', [8,4,4,2,4,4,8]), ('~', [0,0,0,10,0,0,0]),
];

fn glyph(c: char) -> [u8; 7] {
    FONT.iter().find(|(ch, _)| *ch == c).map(|(_, g)| *g)
        .unwrap_or([14, 17, 1, 2, 4, 0, 4]) // '?' for unsupported characters
}

#[cfg(test)]
mod bench {
    use super::*;
    #[test]
    fn measure_throughput() {
        let t = std::time::Instant::now();
        let s = "Hello world Привет мир".repeat(3000);
        let w = measure_text(&s, 16.0, false);
        eprintln!("BENCH measure {} chars: {:?} width={}", s.len(), t.elapsed(), w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage(ch: char, size: f32, bold: bool) -> Vec<u8> {
        let shaped = shape_text(&ch.to_string(), size, bold, true);
        shaped.placements.first().map(|p| p.glyph.bitmap.clone()).unwrap_or_default()
    }

    fn ink(ch: char, size: f32, bold: bool) -> usize {
        coverage(ch, size, bold).iter().filter(|&&v| v > 0).count()
    }

    #[test]
    fn rgba_fill_matches_scalar_for_all_lengths() {
        let c = [0x12, 0x34, 0x56, 0x78];
        for len in 0..96 {
            let mut fast = vec![0xffu8; len];
            fill_rgba(&mut fast, c);
            let scalar: Vec<u8> = (0..len).map(|i| c[i % 4]).collect();
            assert_eq!(fast, scalar, "SIMD/scalar mismatch at {len} bytes");
        }
    }

    #[test]
    fn drop_shadow_blend_and_radial_gradient_helpers() {
        let mut r = Raster::new(40, 40, 0xffffffff);
        r.drop_shadow(10, 10, 10, 10, 2.0, 3.0, 4.0, 0x6600_0000);
        assert!(r.pixels.iter().any(|&v| v < 250), "shadow should darken some pixels");

        let mut b = Raster::new(4, 4, 0xffffffff);
        b.blend_region(0, 0, 4, 4, "multiply", 0xff808080);
        assert!(b.pixels[0] < 200, "multiply should darken white");

        let mut g = Raster::new(20, 20, 0xffffffff);
        g.draw_radial_gradient(0, 0, 20, 20, &[(0.0, 0xffff_0000), (1.0, 0xff00_00ff)]);
        assert_eq!(g.pixels[(10 * 20 + 10) * 4], 255);
        assert!(g.pixels[2] > 100, "radial edge should blend colour");
    }

    #[test]
    fn vertical_text_rotates() {
        let mut r = Raster::new(100, 100, 0xffffffff);
        r.text_vertical(20, 20, "ABC", 0xff000000, 20.0, false, true);
        assert!(r.pixels.iter().any(|&v| v == 0), "vertical text should draw ink");
    }

    #[test]
    fn svg_relative_commands_and_arcs() {
        let mut r = Raster::new(40, 40, 0xffffffff);
        r.draw_path("M5 5 l20 0 l0 20 l-20 0 z", 0xff000000);
        assert_eq!(r.pixels[(15 * 40 + 15) * 4], 0, "relative path should fill a square");

        let mut arc = Raster::new(40, 40, 0xffffffff);
        arc.draw_path("M5 20 A10 10 0 0 1 25 20 L25 30 L5 30 Z", 0xff000000);
        let black = arc.pixels.chunks_exact(4).filter(|p| p[0] == 0).count();
        assert!(black > 20, "arc shape should have a filled interior");
    }

    #[test]
    fn clip_and_mask_helpers() {
        let mut r = Raster::new(20, 20, 0xffffffff);
        r.rect(2, 2, 16, 16, 0xff000000);
        r.clip_inset(2, 2, 16, 16, 4, 0xffff_ffff);
        assert_eq!(r.pixels[(2 * 20 + 2) * 4], 255, "corner should be clipped");
        assert_eq!(r.pixels[(10 * 20 + 10) * 4], 0, "centre stays black");

        let mut c = Raster::new(20, 20, 0xffffffff);
        c.clip_circle(0, 0, 20, 20, 0xff000000);
        assert_eq!(c.pixels[(0 * 20 + 0) * 4], 0);
        assert_eq!(c.pixels[(10 * 20 + 10) * 4], 255);

        let mut m = Raster::new(2, 2, 0xffffffff);
        m.mask_gradient(0, 0, 2, 2, &[(0.0, 0xff00_0000), (1.0, 0x0000_0000)], true);
        assert!(m.pixels[3] > 200 && m.pixels[7] < 200 && m.pixels[7] > 80,
            "mask should fade alpha: {:?}", m.pixels.iter().step_by(4).collect::<Vec<_>>());
    }

    #[test]
    fn grayscale_and_blur_regions() {
        let mut r = Raster::new(8, 8, 0xffffffff);
        r.rect(2, 2, 4, 4, 0xffff0000);
        r.grayscale_region(0, 0, 8, 8, 1.0);
        let p = r.pixels[3 * 4 * 8 + 3 * 4..3 * 4 * 8 + 3 * 4 + 3].to_vec();
        assert_eq!(p[0], p[1], "grayscale must neutralise colour: {:?}", p);
        assert_eq!(p[1], p[2]);

        let mut b = Raster::new(8, 8, 0xffffffff);
        b.rect(3, 3, 2, 2, 0xff000000);
        b.blur_region(0, 0, 8, 8, 2.0);
        assert!(b.pixels[(3 * 8 + 2) * 4] > 0 && b.pixels[(3 * 8 + 2) * 4] < 255,
            "blur should soften the edge: {}", b.pixels[(3 * 8 + 2) * 4]);
    }

    #[test]
    fn svg_primitives_and_gradient() {
        let mut r = Raster::new(40, 40, 0xffffffff);
        r.draw_circle(20, 20, 10, 0xff000000);
        assert_eq!(r.pixels[(20 * 40 + 20) * 4], 0);
        assert_eq!(r.pixels[(20 * 40 + 2) * 4], 255, "outside the circle stays white");

        let mut p = Raster::new(40, 40, 0xffffffff);
        p.draw_polygon(&[(0.0, 0.0), (30.0, 0.0), (30.0, 30.0)], 0xff000000);
        assert_eq!(p.pixels[(10 * 40 + 20) * 4], 0);

        let mut path = Raster::new(40, 40, 0xffffffff);
        path.draw_path("M2 2 L30 2 L30 30 Z", 0xff000000);
        assert_eq!(path.pixels[(10 * 40 + 20) * 4], 0);

        let mut grad = Raster::new(20, 10, 0xffffffff);
        grad.draw_gradient(0, 0, 20, 10, &[(0.0, 0xffff0000), (1.0, 0xff0000ff)], true);
        let left = grad.pixels[5 * 4 * 4];
        let right = grad.pixels[5 * 4 * 4 + 19 * 4];
        assert!(left > 180 && right < 80, "gradient ends: {left} {right}");
    }

    #[test]
    fn bilinear_image_scaling() {
        let mut img = Image::new(2, 2);
        img.set(0, 0, [0, 0, 0, 255]);
        img.set(1, 0, [255, 255, 255, 255]);
        img.set(0, 1, [0, 0, 0, 255]);
        img.set(1, 1, [255, 255, 255, 255]);
        let mut r = Raster::new(4, 4, 0xffffffff);
        r.image_smooth(0, 0, &img, 4, 4);
        let mid = r.pixels[1 * 4 * 4 + 1 * 4];
        assert!(mid > 60 && mid < 200, "bilinear blend should be grey: {mid}");
        let mut p = Raster::new(4, 4, 0xffffffff);
        p.image_pixelated(0, 0, &img, 4, 4);
        assert_eq!(p.pixels[1 * 4 * 4 + 1 * 4], 0);
    }

    #[test]
    fn raster_drawing() {
        let mut r = Raster::new(40, 20, 0xffffffff);
        r.rect(2, 2, 10, 10, 0xff112233);
        assert_eq!(r.pixels[(2 * 40 + 2) * 4..(2 * 40 + 2) * 4 + 3], [0x11, 0x22, 0x33]);
        assert_eq!(r.pixels[(2 * 40 + 2) * 4 + 3], 255, "opaque rect must stay opaque");
        r.text(1, 1, "Hi", 0xff000000, 8.0, false);
        r.save_png("/tmp/ferrum-render-test.png").unwrap();
    }

    #[test]
    fn ttf_font_is_loaded() {
        assert!(has_ttf_font(), "expected a system TTF font with Cyrillic support");
    }

    #[test]
    fn cyrillic_glyphs_are_not_boxes() {
        for ch in ['П', 'р', 'и', 'в', 'е', 'т', 'м', 'и', 'р', '—', 'ё'] {
            assert!(ink(ch, 16.0, false) > 0, "empty glyph for {ch}");
        }
        assert_ne!(coverage('П', 16.0, false), coverage('Ш', 16.0, false));
        assert_ne!(coverage('П', 16.0, false), coverage('?', 16.0, false));
        assert!(measure_text("Привет мир", 16.0, false) > 0.0);
    }

    #[test]
    fn login_screen_text_measures_and_draws() {
        let text = "Вход — batya@server";
        let w = measure_text(text, 16.0, false);
        assert!(w > 100.0, "implausibly narrow: {w}");
        let shaped = shape_text(text, 16.0, false, true);
        assert!(shaped.placements.len() > 10);
        assert!(shaped.placements.iter().all(|p| p.glyph.bitmap.iter().any(|&v| v > 0)
            || p.glyph.width == 0));
        let mut r = Raster::new(w.ceil() as usize + 8, 32, 0xffffffff);
        r.text(4, 2, text, 0xff000000, 16.0, false);
        assert!(r.pixels.chunks_exact(4).any(|p| p[0] < 200), "nothing was drawn");
        r.save_png("/tmp/ferrum-cyrillic-test.png").unwrap();
    }

    #[test]
    fn mixed_scripts_and_punctuation() {
        let text = "Привет, batya@server! 123 — готово.";
        let w = measure_text(text, 14.0, false);
        assert!(w > 150.0, "implausibly narrow: {w}");
        let bold_w = measure_text(text, 14.0, true);
        assert!(bold_w > 0.0 && (bold_w - w).abs() < w * 0.5);
        assert!(ink('⚡', 16.0, false) > 0, "symbol fallback missing for ⚡");
        assert!(ink('👁', 16.0, false) > 0, "symbol fallback missing for 👁");
        assert!(ink('语', 16.0, false) > 0, "CJK fallback missing for 语");
        assert!(ink('中', 16.0, false) > 0, "CJK fallback missing for 中");
        assert!(ink('✓', 16.0, false) > 0, "checkmark glyph missing");
        assert!(ink('«', 16.0, false) > 0 && ink('»', 16.0, false) > 0, "guillemets missing");
        let mixed = "Привет ⚡ 👁 «мир» — готово";
        let shapes = shape_text(mixed, 16.0, false, true);
        let visible = mixed.chars().filter(|c| !c.is_whitespace()).count();
        assert!(shapes.placements.len() >= visible - 2);
        assert!(shapes.placements.iter().filter(|p| p.glyph.bitmap.iter().any(|&v| v > 0)).count()
            >= visible - 2, "mixed RU+emoji text produced empty glyphs");
    }

    #[test]
    fn width_tracks_wrapping_and_newlines() {
        let one = measure_text("Привет мир", 16.0, false);
        let two = measure_text("Привет мир Привет мир", 16.0, false);
        assert!(two > one * 1.8);
        let two_lines = measure_text("Привет\nмир", 16.0, false);
        assert!(two_lines < two);
        assert_eq!(shape_text("a\nb", 16.0, false, true).placements.iter()
            .map(|p| p.line).max().unwrap_or(0), 1);
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    fn red(r: &Raster, x: i32, y: i32) -> u8 {
        r.pixels[((y as usize) * r.width + x as usize) * 4]
    }

    fn alpha(r: &Raster, x: i32, y: i32) -> u8 {
        r.pixels[((y as usize) * r.width + x as usize) * 4 + 3]
    }

    #[test]
    fn sdf_rounded_rect_has_soft_corners_and_full_interior() {
        let mut r = Raster::new(40, 40, 0xffff_ffff);
        r.fill_rounded_rect(4, 4, 32, 32, 8.0, 0xff00_0000);
        assert_eq!(red(&r, 20, 20), 0, "interior must be fully covered");
        assert_eq!(red(&r, 4, 4), 255, "corner outside the arc must stay empty");
        let edge = red(&r, 6, 6);
        assert!(edge > 0 && edge < 255, "arc pixel should be partially covered: {edge}");
        // All four corners use the same distance field.
        assert_eq!(red(&r, 35, 4), red(&r, 4, 4));
        assert_eq!(red(&r, 4, 35), red(&r, 4, 4));
        assert_eq!(red(&r, 35, 35), red(&r, 4, 4));
    }

    #[test]
    fn sdf_stroke_rounded_rect_is_thin_and_hollow() {
        let mut r = Raster::new(40, 40, 0xffff_ffff);
        r.stroke_rounded_rect(4, 4, 32, 32, 8.0, 1.5, 0xff00_0000);
        assert_eq!(red(&r, 20, 20), 255, "stroke must not fill the centre");
        let left = red(&r, 4, 20);
        let top = red(&r, 20, 4);
        assert!(left > 0 && left < 200, "thin edge should be antialiased: {left}");
        assert_eq!(left, top);
        assert_eq!(red(&r, 8, 20), 255, "stroke must stay inside the border band");
    }

    #[test]
    fn sdf_circle_has_partial_diagonal_edge() {
        let mut r = Raster::new(40, 40, 0xffff_ffff);
        r.fill_circle_aa(20, 20, 8.0, 0xff00_0000);
        assert_eq!(red(&r, 20, 20), 0);
        assert_eq!(red(&r, 11, 20), 255, "pixel beyond the radius must be empty");
        let diagonal = red(&r, 14, 14);
        assert!(diagonal > 0 && diagonal < 255, "diagonal edge should be soft: {diagonal}");
    }

    #[test]
    fn coverage_from_sd_clamps_and_handles_nan() {
        assert_eq!(coverage_from_sd(-1.0), 255);
        assert_eq!(coverage_from_sd(0.0), 128);
        assert_eq!(coverage_from_sd(1.0), 0);
        assert_eq!(coverage_from_sd(f32::NAN), 0);
    }

    #[test]
    fn icons_stay_inside_their_16px_cell() {
        let icons: [(&str, fn(&mut Raster, i32, i32, u32)); 8] = [
            ("left", Raster::icon_arrow_left),
            ("right", Raster::icon_arrow_right),
            ("reload", Raster::icon_reload),
            ("close", Raster::icon_close),
            ("plus", Raster::icon_plus),
            ("lock", Raster::icon_lock),
            ("search", Raster::icon_search),
            ("menu", Raster::icon_menu_dots),
        ];
        for (name, draw) in icons {
            let mut r = Raster::new(24, 24, 0);
            draw(&mut r, 4, 4, 0xff00_0000);
            let mut inside = 0;
            for yy in 0..24 {
                for xx in 0..24 {
                    let a = alpha(&r, xx, yy);
                    let within = (4..20).contains(&xx) && (4..20).contains(&yy);
                    assert!(!(a > 0 && !within), "{name} escaped its cell at ({xx}, {yy})");
                    if a > 0 { inside += 1; }
                }
            }
            assert!(inside > 10, "{name} did not draw anything");
        }
    }

    #[test]
    fn filled_star_covers_center_unlike_outline() {
        let mut outline = Raster::new(16, 16, 0);
        let mut filled = Raster::new(16, 16, 0);
        outline.icon_star(0, 0, 0xff00_0000, false);
        filled.icon_star(0, 0, 0xff00_0000, true);
        assert_eq!(alpha(&outline, 8, 8), 0, "outline star should be hollow at its centre");
        assert!(alpha(&filled, 8, 8) > 0, "filled star should cover its centre");
        assert!(filled.pixels.chunks_exact(4).any(|p| p[3] > 0));
    }
}
