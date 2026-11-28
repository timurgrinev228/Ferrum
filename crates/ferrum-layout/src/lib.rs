//! Box model layout: block stacking, inline text flow, inline-block objects,
//! line breaking, text alignment and simple list markers.

use ferrum_css::{ComputedStyle, Display, Edge, Stylesheet, compute, parse_color};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use ferrum_html::{Dom, NodeId};
use std::ops::Range;

/// Default depth ceiling for recursive layout descent. Past this point the
/// subtree is collapsed into an estimated height instead of recursing, so a
/// pathological DOM chain cannot overflow the native stack.
pub const MAX_LAYOUT_DEPTH: usize = if cfg!(debug_assertions) { 24 } else { 64 };

#[derive(Clone, Debug)]
pub struct Box {
    pub node: Option<NodeId>,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub style: ComputedStyle,
    pub children: Vec<usize>,
    pub runs: Vec<usize>,
    pub z_index: i32,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub text: String,
    pub x: f32, pub y: f32,
    pub width: f32, pub height: f32,
    pub style: ComputedStyle,
    pub node: NodeId,
}

/// A background image request. The host resolves `url` and can paint it
/// before the box contents; no network access happens inside the layout crate.
#[derive(Clone, Debug)]
pub struct BackgroundImage {
    pub url: String,
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub size: String,
    pub position: String,
}

#[derive(Clone, Debug)]
pub struct ImageHint {
    pub node: NodeId,
    pub rendering: String,
    pub position: String,
}

#[derive(Clone, Debug)]
pub struct GradientRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub horizontal: bool,
    pub stops: Vec<(f32, u32)>,
}

#[derive(Clone, Debug)]
pub enum SvgPrimitive {
    Rect { x: f32, y: f32, width: f32, height: f32, rx: f32, ry: f32, fill: u32, stroke: u32, stroke_width: f32 },
    Circle { cx: f32, cy: f32, r: f32, fill: u32, stroke: u32, stroke_width: f32 },
    Ellipse { cx: f32, cy: f32, rx: f32, ry: f32, fill: u32, stroke: u32, stroke_width: f32 },
    Line { x1: f32, y1: f32, x2: f32, y2: f32, stroke: u32, stroke_width: f32 },
    Polyline { points: Vec<(f32, f32)>, stroke: u32, stroke_width: f32 },
    Polygon { points: Vec<(f32, f32)>, fill: u32, stroke: u32, stroke_width: f32 },
    Path { d: String, fill: u32, stroke: u32, stroke_width: f32 },
}

#[derive(Clone, Debug)]
pub struct SvgText {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub font_size: f32, pub fill: u32, pub text: String,
}

#[derive(Clone, Debug)]
pub struct SvgShape {
    pub node: NodeId,
    pub x: f32, pub y: f32,
    pub scale_x: f32, pub scale_y: f32,
    pub primitive: SvgPrimitive,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    pub a: f32, pub b: f32, pub c: f32, pub d: f32, pub e: f32, pub f: f32,
}

impl Matrix {
    pub fn identity() -> Self { Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 } }

    fn mul(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }
}

#[derive(Clone, Debug)]
pub struct TransformRequest {
    pub node: NodeId,
    pub box_idx: usize,
    pub matrix: Matrix,
    pub origin_x: f32,
    pub origin_y: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AnimatedValue {
    Number(f32),
    Color(u32),
    Matrix(Matrix),
    Text(String),
}

impl AnimatedValue {
    pub fn as_number(&self) -> Option<f32> {
        match self { Self::Number(v) => Some(*v), _ => None }
    }
    pub fn as_color(&self) -> Option<u32> {
        match self { Self::Color(v) => Some(*v), _ => None }
    }
    pub fn as_matrix(&self) -> Option<Matrix> {
        match self { Self::Matrix(v) => Some(*v), _ => None }
    }
}

#[derive(Clone, Debug)]
pub struct AnimationState {
    pub node: NodeId,
    pub name: String,
    pub duration: f32,
    pub elapsed: f32,
    pub easing: String,
    pub start: Vec<(String, String)>,
    pub end: Vec<(String, String)>,
}

impl AnimationState {
    pub fn progress(&self) -> f32 {
        if self.duration <= 0.0 { 1.0 } else { (self.elapsed / self.duration).clamp(0.0, 1.0) }
    }

    pub fn value(&self, property: &str, progress: f32) -> Option<AnimatedValue> {
        let raw = progress.clamp(0.0, 1.0);
        let p = ease_value(raw, &self.easing);
        let a = self.start.iter().rev().find(|(k, _)| k == property).map(|(_, v)| v.as_str())?;
        let b = self.end.iter().rev().find(|(k, _)| k == property).map(|(_, v)| v.as_str())?;
        interpolate_values(a, b, p)
    }
}

fn ease_value(progress: f32, easing: &str) -> f32 {
    match easing {
        "ease-in" => progress * progress,
        "ease-out" => 1.0 - (1.0 - progress) * (1.0 - progress),
        "step-end" => if progress >= 1.0 { 1.0 } else { 0.0 },
        "step-start" => if progress > 0.0 { 1.0 } else { 0.0 },
        _ => progress * progress * (3.0 - 2.0 * progress), // ease / ease-in-out
    }
}

fn interpolate_values(a: &str, b: &str, p: f32) -> Option<AnimatedValue> {
    let clean = |v: &str| v.trim().trim_matches(';').to_string();
    let (a, b) = (clean(a), clean(b));
    if let (Ok(x), Ok(y)) = (a.parse::<f32>(), b.parse::<f32>()) {
        return Some(AnimatedValue::Number(x + (y - x) * p));
    }
    if let (Some(x), Some(y)) = (parse_css_color(&a), parse_css_color(&b)) {
        let ca = ferrum_render::rgba(x);
        let cb = ferrum_render::rgba(y);
        let ch = |i: usize| -> u8 { (ca[i] as f32 * (1.0 - p) + cb[i] as f32 * p).round() as u8 };
        let color = (ch(3) as u32) << 24 | (ch(0) as u32) << 16 | (ch(1) as u32) << 8 | ch(2) as u32;
        return Some(AnimatedValue::Color(color));
    }
    let (ma, mb) = (parse_transform(&a), parse_transform(&b));
    if a.contains('(') && b.contains('(') && ma.a != 0.0 && mb.a != 0.0 {
        let mix = |x: f32, y: f32| x + (y - x) * p;
        return Some(AnimatedValue::Matrix(Matrix {
            a: mix(ma.a, mb.a), b: mix(ma.b, mb.b), c: mix(ma.c, mb.c),
            d: mix(ma.d, mb.d), e: mix(ma.e, mb.e), f: mix(ma.f, mb.f),
        }));
    }
    Some(AnimatedValue::Text(if p < 0.5 { a } else { b }))
}

#[derive(Clone, Debug)]
pub struct WritingModeRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub mode: String,
}

#[derive(Clone, Debug)]
pub struct SvgGradientRequest {
    pub node: NodeId,
    pub id: String,
    pub radial: bool,
    pub stops: Vec<(f32, u32)>,
}

#[derive(Clone, Debug)]
pub struct SvgFillLink {
    pub node: NodeId,
    pub gradient_id: String,
}

#[derive(Clone, Debug)]
pub struct SvgImageRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub href: String,
}

#[derive(Clone, Debug)]
pub struct SvgUseRequest {
    pub node: NodeId,
    pub target: Option<NodeId>,
    pub target_tag: Option<String>,
    pub x: f32, pub y: f32,
}

#[derive(Clone, Debug)]
pub struct ScrollSnapRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub snap_type: String,
    pub align: String,
}

#[derive(Clone, Debug)]
pub struct AnimationRequest {
    pub node: NodeId,
    pub name: String,
    pub duration: f32,
    pub start: Vec<(String, String)>,
    pub end: Vec<(String, String)>,
    pub is_transition: bool,
    pub easing: String,
}

#[derive(Clone, Debug)]
pub struct ClipRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub kind: String,
    pub amount: f32,
}

#[derive(Clone, Debug)]
pub struct MaskRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub horizontal: bool,
    pub stops: Vec<(f32, u32)>,
}

#[derive(Clone, Debug)]
pub struct FilterRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub kind: String,
    pub amount: f32,
    pub params: Vec<f32>,
    pub color: u32,
}

#[derive(Clone, Debug)]
pub struct AnchorRequest {
    pub node: NodeId,
    pub name: String,
    pub target: Option<NodeId>,
    pub edge: String,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
}

#[derive(Clone, Debug)]
pub struct ViewTransitionRequest {
    pub node: NodeId,
    pub name: String,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
}

#[derive(Clone, Debug)]
pub struct ImageSourceRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub candidates: Vec<(String, Option<f32>)>,
    pub chosen: String,
}

#[derive(Clone, Debug)]
pub struct ScrollRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub behavior: String,
    pub margin_top: f32,
}

#[derive(Clone, Debug)]
pub struct SvgForeignObject {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
}

#[derive(Clone, Debug)]
pub struct SvgPaintRequest {
    pub node: NodeId,
    pub kind: String,
    pub id: String,
}

#[derive(Clone, Debug)]
pub struct BlendRequest {
    pub node: NodeId,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub mode: String,
}

pub struct Layout {
    pub boxes: Vec<Box>,
    pub runs: Vec<Run>,
    pub width: f32,
    pub height: f32,
    pub background_images: Vec<BackgroundImage>,
    pub image_hints: Vec<ImageHint>,
    pub gradients: Vec<GradientRequest>,
    pub svg_shapes: Vec<SvgShape>,
    pub svg_texts: Vec<SvgText>,
    pub transforms: Vec<TransformRequest>,
    pub filters: Vec<FilterRequest>,
    pub sticky: Vec<(NodeId, f32, f32)>,
    pub clips: Vec<ClipRequest>,
    pub masks: Vec<MaskRequest>,
    pub blends: Vec<BlendRequest>,
    pub scrolls: Vec<ScrollRequest>,
    pub svg_paints: Vec<SvgPaintRequest>,
    pub foreign_objects: Vec<SvgForeignObject>,
    pub image_sources: Vec<ImageSourceRequest>,
    pub view_transitions: Vec<ViewTransitionRequest>,
    pub anchors: Vec<AnchorRequest>,
    pub animations: Vec<AnimationRequest>,
    pub animation_states: Vec<AnimationState>,
    pub scroll_snaps: Vec<ScrollSnapRequest>,
    pub writing_modes: Vec<WritingModeRequest>,
    pub svg_images: Vec<SvgImageRequest>,
    pub svg_uses: Vec<SvgUseRequest>,
    pub svg_gradients: Vec<SvgGradientRequest>,
    pub svg_fill_links: Vec<SvgFillLink>,
    pub counter_values: HashMap<NodeId, HashMap<String, i32>>,
    pub fragments: Vec<FragmentRequest>,
    pub ruby: Vec<RubyRequest>,
    pub math: Vec<MathRequest>,
}

impl Layout {
    /// Advance all animation/transition states and return their current values.
    /// The host can apply these to boxes/runs; layout itself stays static.
    pub fn advance_animations(&mut self, elapsed_seconds: f32) -> Vec<(NodeId, String, AnimatedValue)> {
        let mut values = Vec::new();
        for i in 0..self.animation_states.len() {
            let mut state = self.animation_states[i].clone();
            state.elapsed += elapsed_seconds.max(0.0);
            self.animation_states[i] = state.clone();
            let progress = state.progress();
            let mut properties: Vec<String> = state.start.iter().map(|(k, _)| k.clone()).collect();
            for (k, _) in &state.end {
                if !properties.contains(k) { properties.push(k.clone()); }
            }
            for property in properties {
                if let Some(value) = state.value(&property, progress) {
                    values.push((state.node, property, value));
                }
            }
        }
        values
    }
}

/// Parameters for viewport-aware layout. `culling` skips geometry generation
/// for subtrees that cannot intersect `[scroll_y, scroll_y + viewport_height]`;
/// `fragment_height` enables page fragmentation requests.
#[derive(Clone, Copy, Debug)]
pub struct LayoutOptions {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub scroll_y: f32,
    pub culling: bool,
    pub max_depth: usize,
    pub fragment_height: Option<f32>,
    /// When set, subtrees without a known height are skipped using this
    /// estimate. Useful for very large uniform documents; leave `None` for
    /// arbitrary content where height cannot be guessed safely.
    pub fallback_height: Option<f32>,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            viewport_width: 1200.0, viewport_height: 800.0, scroll_y: 0.0,
            culling: true, max_depth: MAX_LAYOUT_DEPTH, fragment_height: None,
            fallback_height: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FragmentRequest {
    pub node: NodeId,
    pub page: usize,
    pub y: f32,
    pub kind: String,
}

#[derive(Clone, Debug)]
pub struct RubyRequest {
    pub node: NodeId,
    pub x: f32,
    pub y: f32,
    pub base: String,
    pub annotation: String,
}

#[derive(Clone, Copy, Debug)]
pub struct MathRequest {
    pub node: NodeId,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Debug, Default)]
struct LayoutCtx {
    options: LayoutOptions,
    /// Dense height table indexed by NodeId. Far cheaper to probe per child
    /// than a hash map — the 500k culling loop touches one slot per node.
    heights: Vec<f32>,
    active_dom: usize,
    dirty: HashSet<usize>,
    facts_dom: usize,
    tags: HashSet<String>,
    classes: HashSet<String>,
    ids: HashSet<String>,
}

thread_local! {
    static LAYOUT_CTX: RefCell<LayoutCtx> = RefCell::new(LayoutCtx {
        options: LayoutOptions::default(),
        heights: Vec::new(),
        active_dom: 0,
        dirty: HashSet::new(),
        facts_dom: 0,
        tags: HashSet::new(),
        classes: HashSet::new(),
        ids: HashSet::new(),
    });
}

#[inline]
fn dom_key(dom: &Dom) -> usize {
    dom as *const Dom as usize
}

/// Last known height of a node, used to skip offscreen subtrees before any
/// style or geometry work happens. Explicit invalidation removes the hint.
#[inline]
fn height_hint(dom: &Dom, node: NodeId) -> Option<f32> {
    let id = node.as_usize();
    LAYOUT_CTX.with(|c| {
        let ctx = c.borrow();
        if ctx.active_dom != dom_key(dom) || ctx.dirty.contains(&id) { return None; }
        ctx.heights.get(id).copied().filter(|h| h.is_finite())
    })
}

fn remember_height(dom: &Dom, node: NodeId, height: f32) {
    let id = node.as_usize();
    LAYOUT_CTX.with(|c| {
        let mut ctx = c.borrow_mut();
        if ctx.active_dom != dom_key(dom) {
            ctx.active_dom = dom_key(dom);
            ctx.heights.clear();
            ctx.dirty.clear();
        }
        if ctx.heights.len() <= id { ctx.heights.resize(id + 1, f32::NAN); }
        ctx.heights[id] = height.max(0.0);
    });
}

#[inline]
fn culled_at(y: f32, height: f32, top: f32, bottom: f32) -> bool {
    y > bottom || y + height < top
}

/// Cheap vertical margin read straight from the style attribute. This avoids
/// matching CSS rules for nodes that are about to be culled anyway.
fn inline_margin(dom: &Dom, node: NodeId) -> f32 {
    let Some(style) = dom.attr(node, "style") else { return 0.0 };
    let mut total = 0.0f32;
    for part in style.split(';') {
        let Some((k, v)) = part.split_once(':') else { continue };
        let k = k.trim();
        let v = v.trim();
        let px = |s: &str| -> f32 {
            s.strip_suffix("px").and_then(|n| n.parse::<f32>().ok()).unwrap_or(0.0)
        };
        match k {
            "margin" | "margin-block" => {
                let vals: Vec<&str> = v.split_whitespace().collect();
                total += match vals.len() {
                    1 => px(vals[0]) * 2.0,
                    2 | 3 => px(vals[0]) + px(vals[2.min(vals.len() - 1)]),
                    4 => px(vals[0]) + px(vals[2]),
                    _ => 0.0,
                };
            }
            "margin-top" | "margin-block-start" => total += px(v),
            "margin-bottom" | "margin-block-end" => total += px(v),
            _ => {}
        }
    }
    total
}

/// Read one `Npx` declaration from inline style without invoking the cascade.
fn inline_px(dom: &Dom, node: NodeId, name: &str) -> Option<f32> {
    let style = dom.attr(node, "style")?;
    for part in style.split(';') {
        if let Some((k, v)) = part.split_once(':') {
            if k.trim() == name {
                if let Some(n) = v.trim().strip_suffix("px").and_then(|n| n.parse::<f32>().ok()) {
                    return Some(n.max(0.0));
                }
            }
        }
    }
    None
}

/// Height that can be established without laying the node out: a cached
/// height from a previous pass, or an explicit inline `height: Npx`.
fn estimated_height(dom: &Dom, node: NodeId) -> Option<f32> {
    if let Some(h) = height_hint(dom, node) { return Some(h); }
    if let Some(h) = inline_px(dom, node, "height") { return Some(h); }
    ctx_options().fallback_height.map(|h| h.max(0.0))
}

/// Populate height hints for the whole DOM once, using a deliberately cheap
/// structural estimate: no selector matching, no text shaping, no box
/// allocation. This lets the real layout pass cull offscreen subtrees on the
/// very first run instead of laying out every node in the document.
fn prime_height_hints(dom: &Dom, root: NodeId) {
    let mut stack: Vec<(NodeId, bool)> = vec![(root, false)];
    let mut heights: Vec<f32> = Vec::with_capacity(dom.nodes.len());
    while let Some((node, exiting)) = stack.pop() {
        if !exiting {
            stack.push((node, true));
            for child in dom.children(node) { stack.push((child, false)); }
            continue;
        }
        let height = match &dom.nodes[node].kind {
            ferrum_html::NodeKind::Text(text) => {
                let chars = text.as_str().chars().count().max(1) as f32;
                (chars * 7.5 / 320.0).ceil().max(1.0) * 18.0
            }
            ferrum_html::NodeKind::Element { .. } => {
                let mut total = 0.0f32;
                for child in dom.children(node) {
                    total += heights.get(child.as_usize()).copied().unwrap_or(18.0);
                }
                if total <= 0.0 { 18.0 }
                else { total + inline_px(dom, node, "padding-top").unwrap_or(0.0)
                    + inline_px(dom, node, "padding-bottom").unwrap_or(0.0) }
            }
            _ => 0.0,
        };
        let h = height.max(1.0);
        if heights.len() <= node.as_usize() { heights.resize(node.as_usize() + 1, 18.0); }
        heights[node.as_usize()] = h;
        remember_height(dom, node, h);
    }
}

/// Snapshot the tags/classes/ids present in the document. Used to discard
/// selectors that can never match (e.g. theme rules for a class that is not
/// on any node) before running the expensive ancestor walk.
fn prime_dom_facts(dom: &Dom, root: NodeId) {
    LAYOUT_CTX.with(|cell| {
        let mut ctx = cell.borrow_mut();
        if ctx.facts_dom == dom_key(dom) && !ctx.tags.is_empty() { return; }
        ctx.facts_dom = dom_key(dom);
        ctx.tags.clear();
        ctx.classes.clear();
        ctx.ids.clear();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            if let Some(tag) = dom.tag(n) { ctx.tags.insert(tag.to_ascii_lowercase()); }
            if let Some(id) = dom.attr(n, "id") { ctx.ids.insert(id.to_string()); }
            if let Some(classes) = dom.attr(n, "class") {
                for c in classes.split_whitespace() { ctx.classes.insert(c.to_string()); }
            }
            for child in dom.children(n) { stack.push(child); }
        }
    });
}

#[inline]
fn fact_present(key: &RuleKey) -> bool {
    LAYOUT_CTX.with(|c| {
        let ctx = c.borrow();
        match key {
            RuleKey::Tag(t) => ctx.tags.contains(t),
            RuleKey::Class(k) => ctx.classes.contains(k),
            RuleKey::Id(i) => ctx.ids.contains(i),
        }
    })
}

fn ctx_options() -> LayoutOptions {
    LAYOUT_CTX.with(|c| c.borrow().options)
}

fn set_ctx_options(options: LayoutOptions) {
    LAYOUT_CTX.with(|c| {
        let mut ctx = c.borrow_mut();
        ctx.options = options;
        ctx.dirty.clear();
    });
}

/// Invalidate a node and all its descendants: style, declaration, height,
/// shaping and bidi caches for that subtree are dropped on the next pass.
pub fn invalidate(dom: &Dom, node: NodeId) {
    let ids: Vec<usize> = {
        let mut out = vec![node.as_usize()];
        let mut i = 0;
        while i < out.len() {
            for child in dom.children(NodeId::from(out[i])) { out.push(child.as_usize()); }
            i += 1;
        }
        out
    };
    let key_set: HashSet<usize> = ids.iter().copied().collect();
    let ptr = dom_key(dom);
    STYLE_CACHE.with(|c| c.borrow_mut().retain(|k, _| k.0 != ptr || !key_set.contains(&k.1.as_usize())));
    DECL_CACHE.with(|c| c.borrow_mut().retain(|k, _| k.0 != ptr || !key_set.contains(&k.1.as_usize())));
    MATCH_CACHE.with(|c| c.borrow_mut().retain(|k, _| k.0 != ptr || !key_set.contains(&k.1.as_usize())));
    MATCH_RESULT_CACHE.with(|c| c.borrow_mut().retain(|k, _| k.0 != ptr || !key_set.contains(&k.1.as_usize())));
    LAYOUT_CTX.with(|c| {
        let mut ctx = c.borrow_mut();
        if ctx.active_dom != ptr {
            ctx.active_dom = ptr;
            ctx.heights.clear();
        }
        for id in ids {
            ctx.dirty.insert(id);
            if ctx.heights.len() > id { ctx.heights[id] = f32::NAN; }
        }
    });
}

/// Drop every persistent cache: computed styles, declarations, matched
/// rule sets, CSS variables, text widths, shaping/bidi results and the
/// layout context's height/dirty tables. Call after laying out a very large
/// page to release retained memory; the next layout rebuilds only what it
/// actually touches.
pub fn clear_caches() {
    STYLE_CACHE.with(|c| c.borrow_mut().clear());
    DECL_CACHE.with(|c| c.borrow_mut().clear());
    MATCH_CACHE.with(|c| c.borrow_mut().clear());
    CSS_VAR_CACHE.with(|c| c.borrow_mut().clear());
    RULE_INDEX.with(|c| c.borrow_mut().clear());
    MATCH_RESULT_CACHE.with(|c| c.borrow_mut().clear());
    SHAPE_CACHE.with(|c| c.borrow_mut().clear());
    WIDTH_CACHE.with(|c| c.borrow_mut().clear());
    LAYOUT_CTX.with(|c| {
        let mut ctx = c.borrow_mut();
        ctx.heights.clear();
        ctx.dirty.clear();
        ctx.active_dom = 0;
        ctx.facts_dom = 0;
        ctx.tags.clear();
        ctx.classes.clear();
        ctx.ids.clear();
    });
}

/// Alias kept for existing callers.
pub fn invalidate_all() {
    clear_caches();
}

/// Width of a text run in pixels. Uses the same font metrics as the rasteriser.
pub fn measure(text: &str, font_size: f32) -> f32 {
    ferrum_render::measure_text(text, font_size, false)
}

thread_local! {
    static WIDTH_CACHE: RefCell<HashMap<(u64, u16, bool), f32>> =
        RefCell::new(HashMap::new());
}

fn layout_text_hash(text: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Advance widths at 16px for printable ASCII, measured from the default
/// rasteriser font. Used only for long ASCII runs where per-character
/// shaping would otherwise dominate layout time.
const ASCII_ADVANCE_REGULAR: [f32; 95] = [5.08594,6.41406,7.35938,13.40625,10.17969,15.20312,12.47656,4.39844,6.24219,6.24219,8.00000,13.40625,5.08594,5.77344,5.08594,5.39062,10.17969,10.17969,10.17969,10.17969,10.17969,10.17969,10.17969,10.17969,10.17969,10.17969,5.39062,5.39062,13.40625,13.40625,13.40625,8.49219,16.00000,10.94531,10.97656,11.17188,12.32031,10.10938,9.20312,12.39844,12.03125,4.71875,4.71875,10.49219,8.91406,13.80469,11.96875,12.59375,9.64844,12.59375,11.11719,10.15625,9.77344,11.71094,10.94531,15.82031,10.96094,9.77344,10.96094,6.24219,5.39062,6.24219,13.40625,8.00000,8.00000,9.80469,10.15625,8.79688,10.15625,9.84375,5.63281,10.15625,10.14062,4.44531,4.44531,9.26562,4.44531,15.58594,10.14062,9.78906,10.15625,10.15625,6.57812,8.33594,6.27344,10.14062,9.46875,13.08594,9.46875,9.46875,8.39844,10.17969,5.39062,10.17969,13.40625,];
const ASCII_ADVANCE_BOLD: [f32; 95] = [5.57031,7.29688,8.33594,13.40625,11.13281,16.03125,13.95312,4.89844,7.31250,7.31250,8.36719,13.40625,6.07812,6.64062,6.07812,5.84375,11.13281,11.13281,11.13281,11.13281,11.13281,11.13281,11.13281,11.13281,11.13281,11.13281,6.39844,6.39844,13.40625,13.40625,13.40625,9.28125,16.00000,12.38281,12.19531,11.74219,13.28125,10.92969,10.92969,13.13281,13.39062,5.95312,5.95312,12.39844,10.19531,15.92188,13.39062,13.60156,11.72656,13.60156,12.32031,11.52344,10.91406,12.99219,12.38281,17.64844,12.33594,11.58594,11.60156,7.31250,5.84375,7.31250,13.40625,8.00000,8.00000,10.79688,11.45312,9.48438,11.45312,10.85156,6.96094,11.45312,11.39062,5.48438,5.48438,10.64062,5.48438,16.67188,11.39062,10.99219,11.45312,11.45312,7.89062,9.52344,7.64844,11.39062,10.42969,14.78125,10.32031,10.42969,9.31250,11.39062,5.84375,11.39062,13.40625,];

/// Styled variant of [`measure`], used for bold runs and wrapping.
#[inline]
pub fn measure_styled(text: &str, font_size: f32, bold: bool) -> f32 {
    let key = (layout_text_hash(text), (font_size * 4.0).round() as u16, bold);
    if let Some(w) = WIDTH_CACHE.with(|c| c.borrow().get(&key).copied()) { return w; }
    // Shaping a very long ASCII run is quadratic in the rasteriser. Use the
    // pre-measured advance table; the result differs by kerning only.
    if text.is_ascii() && text.bytes().all(|b| b >= 32 && b < 127) {
        let table = if bold { ASCII_ADVANCE_BOLD } else { ASCII_ADVANCE_REGULAR };
        let scale = font_size / 16.0;
        let width: f32 = text.bytes()
            .filter(|&b| b >= 32 && b < 127)
            .map(|b| table[(b - 32) as usize] * scale)
            .sum();
        WIDTH_CACHE.with(|cache| { cache.borrow_mut().insert(key, width); });
        return width;
    }
    // Non-Latin runs trigger expensive fallback-font loading in the rasteriser
    // on the first page. Layout only needs consistent advances, so estimate
    // them by script; the rasteriser still measures exactly when painting.
    if !text.is_ascii() {
        let scale = if bold { 1.05 } else { 1.0 };
        let width: f32 = text.chars().map(|c| {
            let u = c as u32;
            let em = if (0x4E00..=0x9FFF).contains(&u) || (0x3040..=0x30FF).contains(&u)
                || (0x0590..=0x08FF).contains(&u) || (0xAC00..=0xD7AF).contains(&u) {
                1.0
            } else if (0x0400..=0x04FF).contains(&u) || (0x370..=0x3FF).contains(&u) {
                0.6
            } else { 0.55 };
            em * font_size * scale
        }).sum();
        WIDTH_CACHE.with(|cache| { cache.borrow_mut().insert(key, width); });
        return width;
    }
    let width = ferrum_render::measure_text(text, font_size, bold);
    WIDTH_CACHE.with(|c| { c.borrow_mut().insert(key, width); });
    width
}

/// A visually ordered fragment produced by the bidirectional text pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShapedRun {
    pub text: String,
    pub rtl: bool,
    pub level: u8,
}

thread_local! {
    static SHAPE_CACHE: RefCell<HashMap<ShapeKey, Vec<ShapedRun>>> =
        RefCell::new(HashMap::new());
}

#[inline]
fn char_direction(c: char) -> i8 {
    let u = c as u32;
    // Hebrew, Arabic, Syriac, Thaana and the matching presentation blocks.
    if (0x0590..=0x08FF).contains(&u) || (0xFB1D..=0xFEFC).contains(&u) { 1 }
    else if c.is_alphanumeric() { 0 }
    else { -1 }
}

/// Resolve Unicode bidi levels and return runs in visual order. Results are
/// cached by (text, direction, unicode-bidi); the shaping step is pure, so no
/// DOM identity is needed and the cache survives relayouts.
pub fn shape_text(text: &str, direction: &str, unicode_bidi: &str) -> Vec<ShapedRun> {
    let base = if direction.eq_ignore_ascii_case("rtl") { 1u8 } else { 0u8 };
    let override_level = if unicode_bidi.eq_ignore_ascii_case("bidi-override")
        || unicode_bidi.eq_ignore_ascii_case("isolate-override") { Some(base) } else { None };
    let dir_code = base | if unicode_bidi.to_ascii_lowercase().contains("override") { 2 } else { 0 };
    let key: ShapeKey = (0, ferrum_html::NodeId::from(0usize), layout_text_hash(text), 0, dir_code);
    if let Some(hit) = SHAPE_CACHE.with(|c| c.borrow().get(&key).cloned()) { return hit; }

    let mut levels: Vec<u8> = Vec::with_capacity(text.chars().count());
    let mut last_strong = base;
    for c in text.chars() {
        let level = match override_level {
            Some(l) => l,
            None => match char_direction(c) {
                1 => 1,
                0 => 0,
                _ => last_strong,
            },
        };
        if char_direction(c) >= 0 { last_strong = level; }
        levels.push(level);
    }
    let mut out: Vec<ShapedRun> = Vec::new();
    let mut start = 0usize;
    let mut byte_start = 0usize;
    for i in 1..=levels.len() {
        if i == levels.len() || levels[i] != levels[start] {
            let slice = &text[byte_start..];
            let end_chars: usize = slice.char_indices()
                .nth(i - start)
                .map(|(b, _)| b)
                .unwrap_or(slice.len());
            let mut fragment = text[byte_start..byte_start + end_chars].to_string();
            let rtl = levels[start] == 1;
            if rtl {
                fragment = fragment.chars().rev().collect();
            }
            out.push(ShapedRun { text: fragment, rtl, level: levels[start] });
            byte_start += end_chars;
            start = i;
        }
    }
    if base == 1 {
        out.reverse();
    }
    SHAPE_CACHE.with(|c| { c.borrow_mut().insert(key, out.clone()); });
    out
}

/// `ferrum-css` clones the parent style wholesale. Real CSS only inherits
/// typographic properties: geometry that merely came from the parent is
/// dropped, while geometry declared on this element is preserved.
fn reset_if_inherited<T: PartialEq>(value: &mut T, parent: &T, fresh: T) {
    if value == parent { *value = fresh; }
}

fn reset_edge(value: &mut Edge, parent: &Edge) {
    if value.top == parent.top && value.right == parent.right
        && value.bottom == parent.bottom && value.left == parent.left {
        *value = Edge::default();
    }
}

fn css_variables(sheets: &[Stylesheet]) -> HashMap<String, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    sheets.len().hash(&mut hasher);
    for sheet in sheets {
        sheet.rules.len().hash(&mut hasher);
        sheet.properties.len().hash(&mut hasher);
        if let Some(rule) = sheet.rules.first() { rule.selector.hash(&mut hasher); }
        if let Some(rule) = sheet.rules.last() { rule.selector.hash(&mut hasher); }
    }
    let key = (sheets.as_ptr() as usize, sheets.len(), hasher.finish());
    if let Some(hit) = CSS_VAR_CACHE.with(|c| c.borrow().get(&key).cloned()) { return hit; }
    let mut vars = HashMap::new();
    for sheet in sheets {
        for rule in &sheet.rules {
            for (k, v) in &rule.declarations {
                if let Some(name) = k.strip_prefix("--") {
                    vars.insert(name.to_string(), v.trim().to_string());
                }
            }
        }
    }
    for sheet in sheets {
        for property in &sheet.properties {
            if !property.initial.is_empty() {
                vars.entry(property.name.clone()).or_insert_with(|| property.initial.clone());
            }
        }
    }
    CSS_VAR_CACHE.with(|c| { c.borrow_mut().insert(key, vars.clone()); });
    vars
}

fn resolve_vars(value: &str, vars: &HashMap<String, String>) -> String {
    let mut out = value.to_string();
    for _ in 0..4 {
        let mut next = out.clone();
        for (name, replacement) in vars {
            next = next.replace(&format!("var(--{name})"), replacement);
        }
        if next == out { break; }
        out = next;
    }
    // var(--missing, fallback) keeps the fallback when no value was found.
    while let Some(start) = out.find("var(") {
        let rest = &out[start + 4..];
        let Some(end) = rest.find(')') else { break; };
        let inner = &rest[..end];
        let fallback = inner.split_once(',').map(|(_, f)| f.trim().to_string()).unwrap_or_default();
        out.replace_range(start..start + 4 + end + 1, &fallback);
    }
    out
}

fn apply_vars(style: &mut ComputedStyle, declarations: &[(String, String)], vars: &HashMap<String, String>) {
    for (k, v) in declarations {
        if !matches!(k.as_str(), "background" | "background-color" | "color" | "border-color" | "border") { continue; }
        let resolved = resolve_vars(v, vars);
        let color = parse_css_color(resolved.trim());
        match k.as_str() {
            "background" | "background-color" => {
                if let Some(c) = color { style.background = c; }
            }
            "color" => {
                if let Some(c) = color { style.color = c; }
            }
            "border-color" => {
                if let Some(c) = color { style.border_color = c; }
            }
            "border" => {
                if let Some(c) = resolved.split_whitespace().filter_map(parse_color).last() {
                    style.border_color = c;
                }
            }
            _ => {}
        }
    }
}

fn nth_child(index: usize, expr: &str) -> bool {
    let expr = expr.trim().to_ascii_lowercase();
    if expr == "odd" { return index % 2 == 1; }
    if expr == "even" { return index % 2 == 0; }
    if let Ok(n) = expr.parse::<usize>() { return index == n; }
    if let Some((a, b)) = expr.split_once('n') {
        let a = match a.trim() {
            "" | "+" => 1,
            "-" => -1,
            v => v.parse::<i64>().unwrap_or(0),
        };
        let b = b.trim().trim_start_matches('+').parse::<i64>().unwrap_or(0);
        let delta = index as i64 - b;
        return a != 0 && delta % a == 0 && delta / a >= 0;
    }
    false
}

fn take_pseudo(token: &str, name: &str) -> Option<(String, String)> {
    let marker = format!(":{name}(");
    let start = token.find(&marker)?;
    let begin = start + marker.len();
    let mut depth = 1usize;
    let mut end = begin;
    for (i, c) in token[begin..].char_indices() {
        if c == '(' { depth += 1; }
        if c == ')' {
            depth -= 1;
            if depth == 0 { end = begin + i; break; }
        }
    }
    if depth > 0 { return None; }
    let inner = token[begin..end].to_string();
    let mut remaining = String::new();
    remaining.push_str(&token[..start]);
    remaining.push_str(&token[end + 1..]);
    Some((inner, remaining))
}

fn attribute_matches(dom: &Dom, id: NodeId, expr: &str) -> bool {
    let (name, pattern) = if let Some(i) = expr.find("^=") {
        (&expr[..i], Some(("prefix", expr[i + 2..].trim_matches('"').trim_matches('\''))))
    } else if let Some(i) = expr.find("$=") {
        (&expr[..i], Some(("suffix", expr[i + 2..].trim_matches('"').trim_matches('\''))))
    } else if let Some(i) = expr.find("*=") {
        (&expr[..i], Some(("contains", expr[i + 2..].trim_matches('"').trim_matches('\''))))
    } else if let Some(i) = expr.find('=') {
        (&expr[..i], Some(("exact", expr[i + 1..].trim_matches('"').trim_matches('\''))))
    } else {
        (expr, None)
    };
    let Some(value) = dom.attr(id, name.trim()) else { return false; };
    match pattern {
        None => true,
        Some(("exact", p)) => value == p,
        Some(("prefix", p)) => value.starts_with(p),
        Some(("suffix", p)) => value.ends_with(p),
        Some(("contains", p)) => value.contains(p),
        _ => false,
    }
}

fn simple_selector_matches(dom: &Dom, id: NodeId, token: &str) -> bool {
    let mut token = token.to_string();
    for name in ["not", "is", "where"] {
        while let Some((inner, remaining)) = take_pseudo(&token, name) {
            let matched = selector_matches(dom, id, &inner);
            if name == "not" && matched { return false; }
            if (name == "is" || name == "where") && !matched { return false; }
            token = remaining;
        }
    }
    // Attribute selectors are checked here so ^=/$/ *= work in this engine.
    let mut base = token.clone();
    while let Some(start) = base.find('[') {
        let Some(end) = base[start..].find(']') else { break; };
        let expr = &base[start + 1..start + end];
        if !attribute_matches(dom, id, expr) { return false; }
        base.replace_range(start..start + end + 1, "");
    }
    let base_end = base.find(':').unwrap_or(base.len());
    let pseudo_source = base.clone();
    let base = &base[..base_end];
    if !base.is_empty() && !dom.matches(id, base) { return false; }
    for pseudo in pseudo_source[base_end..].split(':').filter(|p| !p.is_empty()) {
        if let Some(expr) = pseudo.strip_prefix("nth-child(").and_then(|s| s.strip_suffix(')')) {
            let index = dom.nodes[id].parent
                .map(|p| dom.children(p).iter()
                    .filter(|&&c| dom.is_element(c))
                    .position(|&c| c == id).unwrap_or(usize::MAX) + 1)
                .unwrap_or(usize::MAX);
            if !nth_child(index, expr) { return false; }
        } else if pseudo.starts_with("first-of-type") || pseudo.starts_with("last-of-type") {
            let tag = dom.tag(id);
            let siblings: Vec<NodeId> = dom.nodes[id].parent
                .map(|p| dom.children(p).iter().copied()
                    .filter(|&c| dom.is_element(c) && dom.tag(c) == tag).collect())
                .unwrap_or_default();
            let matches = if pseudo.starts_with("first") {
                siblings.first() == Some(&id)
            } else { siblings.last() == Some(&id) };
            if !matches { return false; }
        } else if pseudo.starts_with("only-child") {
            let count = dom.nodes[id].parent
                .map(|p| dom.children(p).iter().filter(|&&c| dom.is_element(c)).count())
                .unwrap_or(0);
            if count != 1 { return false; }
        } else if pseudo.starts_with("empty") {
            let has_content = dom.children(id).iter().any(|&c| {
                dom.is_element(c) || matches!(&dom.nodes[c].kind, ferrum_html::NodeKind::Text(t) if !t.as_str().trim().is_empty())
            });
            if has_content { return false; }
        } else if pseudo.starts_with("hover") || pseudo.starts_with("focus") || pseudo.starts_with("active") {
            return false;
        }
    }
    true
}

fn selector_matches(dom: &Dom, id: NodeId, selector: &str) -> bool {
    selector_matches_inner(dom, id, selector)
}

fn selector_matches_inner(dom: &Dom, id: NodeId, selector: &str) -> bool {
    let mut groups = Vec::new();
    let mut depth = 0usize;
    let mut begin = 0usize;
    for (i, c) in selector.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => { groups.push(&selector[begin..i]); begin = i + 1; }
            _ => {}
        }
    }
    groups.push(&selector[begin..]);
    groups.into_iter().any(|group| {
        let parts: Vec<&str> = group.split_whitespace().collect();
        if parts.is_empty() || !simple_selector_matches(dom, id, parts.last().unwrap()) {
            return false;
        }
        let mut ancestor = dom.nodes[id].parent;
        for part in parts[..parts.len() - 1].iter().rev() {
            let mut found = false;
            while let Some(p) = ancestor {
                if dom.is_element(p) && simple_selector_matches(dom, p, part) {
                    found = true;
                    ancestor = dom.nodes[p].parent;
                    break;
                }
                ancestor = dom.nodes[p].parent;
            }
            if !found { return false; }
        }
        true
    })
}

thread_local! {
    static ACTIVE_CONTAINER_WIDTH: Cell<f32> = const { Cell::new(800.0) };
    static SUBGRID_COLS: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
}

fn container_matches(condition: &str, width: f32) -> bool {
    let condition = condition.to_ascii_lowercase();
    for part in condition.split("and") {
        let part = part.trim().trim_matches(|c| c == '(' || c == ')');
        if let Some(value) = part.strip_prefix("min-width") {
            let value = value.trim().trim_start_matches(':').trim();
            if let Some(px) = value.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()) {
                if width < px { return false; }
            }
        }
        if let Some(value) = part.strip_prefix("max-width") {
            let value = value.trim().trim_start_matches(':').trim();
            if let Some(px) = value.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()) {
                if width > px { return false; }
            }
        }
    }
    true
}

fn advanced_selector(selector: &str) -> bool {
    selector.contains(":is(") || selector.contains(":where(") || selector.contains(":not(")
        || selector.contains("first-of-type") || selector.contains("last-of-type")
        || selector.contains("only-child") || selector.contains("nth-child")
        || selector.contains("hover") || selector.contains("focus")
        || selector.contains("active") || selector.contains(":empty")
        || selector.contains("^=") || selector.contains("$=") || selector.contains("*=")
}

fn style_fingerprint(style: &ComputedStyle) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    style.font_size.to_bits().hash(&mut hasher);
    style.font_weight.hash(&mut hasher);
    style.line_height.to_bits().hash(&mut hasher);
    style.color.hash(&mut hasher);
    style.background.hash(&mut hasher);
    style.border_color.hash(&mut hasher);
    style.border_radius.to_bits().hash(&mut hasher);
    style.opacity.to_bits().hash(&mut hasher);
    style.width.map(|v| v.to_bits()).hash(&mut hasher);
    style.height.map(|v| v.to_bits()).hash(&mut hasher);
    style.max_width.map(|v| v.to_bits()).hash(&mut hasher);
    style.min_width.map(|v| v.to_bits()).hash(&mut hasher);
    style.margin.top.to_bits().hash(&mut hasher);
    style.margin.right.to_bits().hash(&mut hasher);
    style.margin.bottom.to_bits().hash(&mut hasher);
    style.margin.left.to_bits().hash(&mut hasher);
    style.padding.top.to_bits().hash(&mut hasher);
    style.padding.right.to_bits().hash(&mut hasher);
    style.padding.bottom.to_bits().hash(&mut hasher);
    style.padding.left.to_bits().hash(&mut hasher);
    style.border_width.top.to_bits().hash(&mut hasher);
    style.border_width.right.to_bits().hash(&mut hasher);
    style.border_width.bottom.to_bits().hash(&mut hasher);
    style.border_width.left.to_bits().hash(&mut hasher);
    match style.display {
        Display::Inline => 0u8, Display::Block => 1, Display::None => 2,
        Display::InlineBlock => 3, Display::Flex => 4,
    }.hash(&mut hasher);
    style.text_align.hash(&mut hasher);
    style.text_decoration.hash(&mut hasher);
    style.font_family.hash(&mut hasher);
    style.font_style.hash(&mut hasher);
    style.position.hash(&mut hasher);
    style.overflow.hash(&mut hasher);
    style.background_image.hash(&mut hasher);
    style.text_decoration_style.hash(&mut hasher);
    style.text_emphasis.hash(&mut hasher);
    hasher.finish()
}

type StyleKey = (usize, NodeId, u64, u32);
type DeclKey = (usize, NodeId, u32);
type ShapeKey = (usize, NodeId, u64, u16, u8);

thread_local! {
    static STYLE_CACHE: RefCell<HashMap<StyleKey, ComputedStyle>> =
        RefCell::new(HashMap::new());
    static MATCH_CACHE: RefCell<HashMap<DeclKey, Vec<Stylesheet>>> =
        RefCell::new(HashMap::new());
    static CSS_VAR_CACHE: RefCell<HashMap<(usize, usize, u64), HashMap<String, String>>> =
        RefCell::new(HashMap::new());
    static RULE_INDEX: RefCell<HashMap<(usize, usize, usize, u64), std::rc::Rc<RuleIndex>>> =
        RefCell::new(HashMap::new());
    static MATCH_RESULT_CACHE: RefCell<HashMap<(usize, NodeId, usize, usize, u32), bool>> =
        RefCell::new(HashMap::new());
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RuleKey { Tag(String), Class(String), Id(String) }

#[derive(Default)]
struct RuleIndex {
    by_tag: HashMap<String, Vec<(usize, usize)>>,
    by_class: HashMap<String, Vec<(usize, usize)>>,
    by_id: HashMap<String, Vec<(usize, usize)>>,
    any: Vec<(usize, usize)>,
    /// Positively required keys (everything outside `:not(...)`). A rule is
    /// hopeless if any of these is absent from the whole document.
    required: Vec<Vec<RuleKey>>,
    offsets: Vec<usize>,
    hopeless: Vec<bool>,
    selectors: Vec<String>,
}

/// Collect keys a selector positively requires. Negated groups are skipped:
/// `:not(.foo)` does not require `.foo` to exist anywhere.
/// Pseudo-classes this static layout engine never activates. A selector that
/// positively requires one of them cannot match any node and is discarded
/// once at index build time.
fn never_matches(selector: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    if lower.contains("::-moz-") || lower.contains("::-webkit-") { return true; }
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    let mut skip = 0u32;
    while i < bytes.len() {
        let c = bytes[i];
        if skip > 0 {
            if c == b'(' || c == b'[' { skip += 1; }
            if c == b')' || c == b']' { skip -= 1; }
            i += 1;
            continue;
        }
        if c == b'[' { skip = 1; i += 1; continue; }
        if c == b':' {
            let mut j = i + 1;
            if j < bytes.len() && bytes[j] == b':' { j += 1; }
            let start = j;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric()
                || bytes[j] == b'-' || bytes[j] == b'_') { j += 1; }
            let name = &lower[start..j];
            if matches!(name, "hover" | "focus" | "focus-visible" | "focus-within"
                | "active" | "visited" | "target") { return true; }
            if j < bytes.len() && bytes[j] == b'(' { skip = 1; i = j + 1; continue; }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    false
}

fn positive_keys(selector: &str) -> Vec<RuleKey> {
    let bytes = selector.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut skip = 0u32;
    while i < bytes.len() {
        let c = bytes[i];
        if skip > 0 {
            if c == b'(' || c == b'[' { skip += 1; }
            if c == b')' || c == b']' { skip -= 1; }
            i += 1;
            continue;
        }
        // Attribute selectors and pseudo-function arguments are not positive
        // requirements: `:is(.a,.b)` is an OR and `:not(...)` is an exclusion.
        if c == b'[' { skip = 1; i += 1; continue; }
        if c == b':' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric()
                || bytes[j] == b'-' || bytes[j] == b'_') { j += 1; }
            if j < bytes.len() && bytes[j] == b'(' { skip = 1; i = j + 1; continue; }
            i += 1;
            continue;
        }
        if c == b'.' || c == b'#' {
            i += 1;
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric()
                || bytes[i] == b'-' || bytes[i] == b'_') { i += 1; }
            if i > start {
                let token = selector[start..i].to_string();
                out.push(if c == b'.' { RuleKey::Class(token) } else { RuleKey::Id(token) });
            }
            continue;
        }
        if c.is_ascii_alphanumeric() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric()
                || bytes[i] == b'-' || bytes[i] == b'_') { i += 1; }
            let prev = if start > 0 { bytes[start - 1] } else { b' ' };
            if !matches!(prev, b'.' | b'#' | b':' | b'[' | b'=' | b'"' | b'\'' | b'-' | b'*') {
                out.push(RuleKey::Tag(selector[start..i].to_ascii_lowercase()));
            }
            continue;
        }
        i += 1;
    }
    out
}

fn rule_keys(selector: &str) -> Vec<RuleKey> {
    let mut out = Vec::new();
    for group in selector.split(',') {
        let last = group.rsplit(|c: char| c.is_whitespace() || matches!(c, '>' | '+' | '~'))
            .find(|s| !s.is_empty()).unwrap_or("");
        let head = last.split([':', '[']).next().unwrap_or("");
        if let Some(pos) = head.find('#') {
            let rest = &head[pos + 1..];
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(rest.len());
            if end > 0 { out.push(RuleKey::Id(rest[..end].to_string())); }
        }
        let mut rest = head;
        while let Some(pos) = rest.find('.') {
            rest = &rest[pos + 1..];
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
                .unwrap_or(rest.len());
            if end > 0 { out.push(RuleKey::Class(rest[..end].to_string())); }
            rest = &rest[end..];
        }
        let tag = head.split(['#', '.']).next().unwrap_or("").trim();
        if !tag.is_empty() && tag != "*" {
            out.push(RuleKey::Tag(tag.to_ascii_lowercase()));
        }
    }
    out
}

fn rule_index(dom: &Dom, sheets: &[Stylesheet]) -> std::rc::Rc<RuleIndex> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for sheet in sheets {
        sheet.rules.len().hash(&mut h);
        if let Some(rule) = sheet.rules.first() { rule.selector.hash(&mut h); }
        if let Some(rule) = sheet.rules.last() { rule.selector.hash(&mut h); }
    }
    let key = (dom_key(dom), sheets.as_ptr() as usize, sheets.len(), h.finish());
    if let Some(hit) = RULE_INDEX.with(|c| c.borrow().get(&key).cloned()) { return hit; }
    let mut index = RuleIndex::default();
    let total: usize = sheets.iter().map(|s| s.rules.len()).sum();
    index.required = vec![Vec::new(); total];
    let mut global = 0usize;
    for sheet in sheets { index.offsets.push(global); global += sheet.rules.len(); }
    global = 0;
    for (si, sheet) in sheets.iter().enumerate() {
        for (ri, rule) in sheet.rules.iter().enumerate() {
            index.required[global] = positive_keys(&rule.selector);
            index.selectors.push(rule.selector.clone());
            global += 1;
            let keys = rule_keys(&rule.selector);
            if keys.is_empty() { index.any.push((si, ri)); continue; }
            for key in keys {
                match key {
                    RuleKey::Tag(t) => index.by_tag.entry(t).or_default().push((si, ri)),
                    RuleKey::Class(c) => index.by_class.entry(c).or_default().push((si, ri)),
                    RuleKey::Id(i) => index.by_id.entry(i).or_default().push((si, ri)),
                }
            }
        }
    }
    // Facts are global for the document, so hopeless rules can be discarded
    // once instead of re-checking every required key for every node.
    index.hopeless = index.required.iter().enumerate()
        .map(|(i, keys)| keys.iter().any(|k| !fact_present(k))
            || never_matches(&index.selectors[i]))
        .collect();
    let index = std::rc::Rc::new(index);
    RULE_INDEX.with(|c| { c.borrow_mut().insert(key, index.clone()); });
    index
}

/// Rules that can possibly apply to this node, in source order. Avoids
/// scanning and full-matching every selector in the stylesheet per node.
fn candidate_rules(dom: &Dom, sheets: &[Stylesheet], node: NodeId) -> Vec<(usize, usize)> {
    if sheets.is_empty() { return Vec::new(); }
    let index = rule_index(dom, sheets);
    let usable = |pair: &(usize, usize)| -> bool {
        !index.hopeless[index.offsets[pair.0] + pair.1]
    };
    let mut out: Vec<(usize, usize)> = index.any.iter().copied().filter(&usable).collect();
    if let Some(tag) = dom.tag(node) {
        if let Some(list) = index.by_tag.get(&tag.to_ascii_lowercase()) {
            out.extend(list.iter().copied().filter(&usable));
        }
    }
    if let Some(id) = dom.attr(node, "id") {
        if let Some(list) = index.by_id.get(id) {
            out.extend(list.iter().copied().filter(&usable));
        }
    }
    if let Some(classes) = dom.attr(node, "class") {
        for class in classes.split_whitespace() {
            if let Some(list) = index.by_class.get(class) {
                out.extend(list.iter().copied().filter(&usable));
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Memoised rule match. `declarations()` and `child_style()` both need the
/// same answer for a (node, rule) pair; compute it once per layout.
fn rule_matches_cached(
    dom: &Dom, node: NodeId, si: usize, ri: usize,
    selector: &str, advanced: bool,
) -> bool {
    let key = (dom_key(dom), node, si, ri, ACTIVE_CONTAINER_WIDTH.get().to_bits());
    if let Some(hit) = MATCH_RESULT_CACHE.with(|c| c.borrow().get(&key).copied()) { return hit; }
    let matched = if advanced {
        selector_matches(dom, node, selector)
    } else {
        dom.matches(node, selector)
    };
    MATCH_RESULT_CACHE.with(|c| { c.borrow_mut().insert(key, matched); });
    matched
}

/// Root style computation uses the same indexed candidate filter as child
/// styles: matching every stylesheet rule against `<html>` is pure overhead.
fn compute_root_style(dom: &Dom, sheets: &[Stylesheet], root: NodeId) -> ComputedStyle {
    let mut groups: Vec<Vec<ferrum_css::Rule>> = sheets.iter().map(|_| Vec::new()).collect();
    for (si, ri) in candidate_rules(dom, sheets, root) {
        let rule = &sheets[si].rules[ri];
        if !rule.container.as_deref().map_or(true, |c|
            container_matches(c, ACTIVE_CONTAINER_WIDTH.get())) { continue; }
        if !rule.supports.as_deref().map_or(true, ferrum_css::supports_ok) { continue; }
        if !rule_matches_cached(dom, root, si, ri, &rule.selector, advanced_selector(&rule.selector)) { continue; }
        groups[si].push(rule.clone());
    }
    let filtered: Vec<Stylesheet> = sheets.iter().enumerate().map(|(si, sheet)| Stylesheet {
        rules: std::mem::take(&mut groups[si]),
        keyframes: sheet.keyframes.clone(),
        layer_order: sheet.layer_order.clone(),
        properties: sheet.properties.clone(),
    }).collect();
    if std::env::var_os("FERRUM_LAYOUT_PROF").is_some() {
        eprintln!("LAYOUT-PROF root-rules {} of {}", filtered.iter().map(|s| s.rules.len()).sum::<usize>(),
            sheets.iter().map(|s| s.rules.len()).sum::<usize>());
    }
    compute(dom, root, &filtered, None)
}

fn child_style(dom: &Dom, sheets: &[Stylesheet], node: NodeId, parent: &ComputedStyle) -> ComputedStyle {
    let cache_key: StyleKey = (
        dom_key(dom), node, style_fingerprint(parent),
        ACTIVE_CONTAINER_WIDTH.get().to_bits(),
    );
    if let Some(cached) = STYLE_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        return cached;
    }
    let match_key: DeclKey = (dom_key(dom), node, ACTIVE_CONTAINER_WIDTH.get().to_bits());
    let tag_selector = dom.tag(node).unwrap_or("*").to_string();
    let cached_matches = MATCH_CACHE.with(|c| c.borrow().get(&match_key).cloned());
    let matching: Vec<Stylesheet> = if let Some(hit) = cached_matches {
        hit
    } else {
        let mut groups: Vec<Vec<ferrum_css::Rule>> = sheets.iter().map(|_| Vec::new()).collect();
        for (si, ri) in candidate_rules(dom, sheets, node) {
            let r = &sheets[si].rules[ri];
            if !r.container.as_deref().map_or(true, |c|
                container_matches(c, ACTIVE_CONTAINER_WIDTH.get())) { continue; }
            if !r.supports.as_deref().map_or(true, ferrum_css::supports_ok) { continue; }
            if !ferrum_css::quick_possible(&r.selector, dom.tag(node),
                dom.attr(node, "class"), dom.attr(node, "id")) { continue; }
            if !rule_matches_cached(dom, node, si, ri, &r.selector, advanced_selector(&r.selector)) { continue; }
            groups[si].push(ferrum_css::Rule {
                selector: if advanced_selector(&r.selector) { tag_selector.clone() } else { r.selector.clone() },
                declarations: r.declarations.clone(),
                origin: r.origin, order: r.order, media: r.media.clone(),
                container: r.container.clone(), supports: r.supports.clone(), layer: r.layer.clone(),
            });
        }
        let matched: Vec<Stylesheet> = sheets.iter().enumerate().map(|(si, sheet)| Stylesheet {
            rules: std::mem::take(&mut groups[si]),
            keyframes: sheet.keyframes.clone(),
            layer_order: sheet.layer_order.clone(),
            properties: sheet.properties.clone(),
        }).collect();
        MATCH_CACHE.with(|c| { c.borrow_mut().insert(match_key, matched.clone()); });
        matched
    };
    let mut style = compute(dom, node, &matching, Some(parent));
    reset_if_inherited(&mut style.width, &parent.width, None);
    reset_if_inherited(&mut style.height, &parent.height, None);
    reset_if_inherited(&mut style.max_width, &parent.max_width, None);
    reset_if_inherited(&mut style.min_width, &parent.min_width, None);
    reset_edge(&mut style.margin, &parent.margin);
    reset_edge(&mut style.padding, &parent.padding);
    reset_edge(&mut style.border_width, &parent.border_width);
    reset_if_inherited(&mut style.background, &parent.background, 0);
    reset_if_inherited(&mut style.border_radius, &parent.border_radius, 0.0);
    reset_if_inherited(&mut style.opacity, &parent.opacity, 1.0);
    reset_if_inherited(&mut style.position, &parent.position, "static".into());
    reset_if_inherited(&mut style.overflow, &parent.overflow, "visible".into());
    if declared_string(dom, sheets, node, "display").as_deref() == Some("grid") {
        style.display = Display::Flex;
    }
    reset_if_inherited(&mut style.text_decoration, &parent.text_decoration, "none".into());
    reset_if_inherited(&mut style.background_image, &parent.background_image, String::new());
    if declared_string(dom, sheets, node, "clip").map_or(false, |v| v.starts_with("rect("))
        && style.height.unwrap_or(999.0) <= 2.0 {
        style.display = Display::None;
    }
    let decls = declarations(dom, sheets, node);
    apply_vars(&mut style, &decls, &css_variables(sheets));
    if style.opacity < 1.0 {
        let k = style.opacity.max(0.0);
        style.color = scale_alpha(style.color, k);
        style.background = scale_alpha(style.background, k);
        style.border_color = scale_alpha(style.border_color, k);
    }
    STYLE_CACHE.with(|c| { c.borrow_mut().insert(cache_key, style.clone()); });
    style
}

thread_local! {
    static DECL_CACHE: RefCell<HashMap<DeclKey, Vec<(String, String)>>> =
        RefCell::new(HashMap::new());
}

fn layout_value(v: &str) -> String {
    let t = v.trim();
    let lower = t.to_ascii_lowercase();
    if let Some(pos) = lower.rfind("!important") {
        if lower[pos..].trim() == "!important" { return t[..pos].trim().to_string(); }
    }
    t.to_string()
}

fn declarations(dom: &Dom, sheets: &[Stylesheet], node: NodeId) -> Vec<(String, String)> {
    let cache_key: DeclKey = (dom_key(dom), node, ACTIVE_CONTAINER_WIDTH.get().to_bits());
    if let Some(cached) = DECL_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) { return cached; }
    let mut out = Vec::new();
    for (si, ri) in candidate_rules(dom, sheets, node) {
        let rule = &sheets[si].rules[ri];
        if rule.container.as_deref().map_or(true, |c| container_matches(c, ACTIVE_CONTAINER_WIDTH.get()))
            && rule.supports.as_deref().map_or(true, ferrum_css::supports_ok)
            && ferrum_css::quick_possible(&rule.selector, dom.tag(node),
                dom.attr(node, "class"), dom.attr(node, "id"))
            && rule_matches_cached(dom, node, si, ri, &rule.selector, advanced_selector(&rule.selector)) {
            out.extend(rule.declarations.iter().map(|(k, v)| (k.clone(), layout_value(v))));
        }
    }
    if let Some(inline) = dom.attr(node, "style") {
        out.extend(ferrum_css::parse_declarations_public(inline).into_iter().map(|(k, v)| (k, layout_value(&v))));
    }
    DECL_CACHE.with(|c| { c.borrow_mut().insert(cache_key, out.clone()); });
    out
}

/// Lengths declared in CSS, resolved with this element's font size. `ferrum-css`
/// resolves `em` against a fixed 800px for width-like properties, so re-read
/// the declaration for layout geometry.
/// Single-declaration lookup that borrows the declaration cache instead of
/// cloning the whole declaration vector on every geometry query.
fn decl_get(dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str) -> Option<String> {
    let cache_key: DeclKey = (dom_key(dom), node, ACTIVE_CONTAINER_WIDTH.get().to_bits());
    if let Some(value) = DECL_CACHE.with(|c| {
        c.borrow().get(&cache_key)
            .and_then(|d| d.iter().rev().find(|(k, _)| k == key))
            .map(|(_, v)| v.clone())
    }) {
        return Some(value);
    }
    declarations(dom, sheets, node).into_iter().rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

fn declared_len_pct(
    dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str,
    font_size: f32, percent_base: f32,
) -> Option<f32> {
    decl_get(dom, sheets, node, key)
        .and_then(|v| ferrum_css::eval_length(v.trim(), font_size, percent_base))
}

fn declared_len(dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str, font_size: f32) -> Option<f32> {
    declared_len_pct(dom, sheets, node, key, font_size, 800.0)
}

fn auto_margins(dom: &Dom, sheets: &[Stylesheet], node: NodeId) -> (bool, bool) {
    let mut left = false;
    let mut right = false;
    for (k, v) in declarations(dom, sheets, node) {
        let parts: Vec<&str> = v.split_whitespace().collect();
        match k.as_str() {
            "margin" => {
                if parts.iter().all(|p| *p == "auto") { left = true; right = true; }
                if parts.len() >= 2 && parts[1] == "auto" { left = true; right = true; }
                if parts.len() >= 4 && (parts[1] == "auto" || parts[3] == "auto") {
                    left = parts[3] == "auto"; right = parts[1] == "auto";
                }
            }
            "margin-left" | "margin-start" => left |= v.trim() == "auto",
            "margin-right" | "margin-end" => right |= v.trim() == "auto",
            _ => {}
        }
    }
    (left, right)
}

/// Turn a DOM text node into inline items, honouring white-space and tab-size.
fn text_items(dom: &Dom, sheets: &[Stylesheet], node: NodeId, style: &ComputedStyle, raw: &str) -> Vec<InlineItem> {
    let whitespace = declared_string(dom, sheets, node, "white-space").unwrap_or_default();
    let preserved = whitespace == "pre" || whitespace == "pre-wrap";
    let pre_line = whitespace == "pre-line";
    let tab_size = declared_len(dom, sheets, node, "tab-size", style.font_size)
        .unwrap_or(8.0).round().max(1.0) as usize;
    let text = if preserved || pre_line {
        raw.replace('\t', &" ".repeat(tab_size))
    } else {
        collapse_ws(raw)
    };
    let text = style_text(dom, sheets, node, style, text);
    let bidi = declared_string(dom, sheets, node, "unicode-bidi").unwrap_or_default();
    let dir_rtl = dom.attr(node, "dir").is_some_and(|d| d.eq_ignore_ascii_case("rtl"));
    let direction = if dir_rtl { "rtl" } else { style.direction.as_str() };
    let rtl = direction.eq_ignore_ascii_case("rtl")
        || bidi.eq_ignore_ascii_case("rtl")
        || bidi.to_ascii_lowercase().contains("override");
    let make_items = |part: &str| -> Vec<InlineItem> {
        if part.is_empty() { return Vec::new(); }
        if rtl {
            shape_text(part, direction, &bidi).into_iter()
                .filter(|r| !r.text.is_empty())
                .map(|r| InlineItem::Text { node, text: r.text, style: style.clone() })
                .collect()
        } else {
            vec![InlineItem::Text { node, text: part.to_string(), style: style.clone() }]
        }
    };
    if pre_line {
        let mut out = Vec::new();
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 { out.push(InlineItem::Break); }
            let part = collapse_ws(part);
            out.extend(make_items(&part));
        }
        out
    } else if preserved {
        let mut out = Vec::new();
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 { out.push(InlineItem::Break); }
            out.extend(make_items(part));
        }
        out
    } else {
        make_items(&text)
    }
}

fn transform_text(dom: &Dom, sheets: &[Stylesheet], node: NodeId, text: String) -> String {
    match declared_string(dom, sheets, node, "text-transform").as_deref() {
        Some("uppercase") => text.to_uppercase(),
        Some("lowercase") => text.to_lowercase(),
        Some("capitalize") => {
            let mut upper = true;
            text.chars().map(|c| {
                if c.is_alphanumeric() {
                    let out = if upper { c.to_uppercase().next().unwrap_or(c) } else { c };
                    upper = false;
                    out
                } else {
                    upper = true;
                    c
                }
            }).collect()
        }
        _ => text,
    }
}

/// Apply `text-transform` and approximate `letter-spacing` for a text token.
fn style_text(dom: &Dom, sheets: &[Stylesheet], node: NodeId, _style: &ComputedStyle, text: String) -> String {
    transform_text(dom, sheets, node, text)
}

fn fit_text(text: &str, size: f32, bold: bool, max_width: f32, ellipsis: bool) -> String {
    if measure_styled(text, size, bold) <= max_width { return text.to_string(); }
    let mut out = String::new();
    for ch in text.chars() {
        let next = format!("{out}{ch}");
        if measure_styled(&next, size, bold) > max_width { break; }
        out.push(ch);
    }
    if ellipsis {
        while !out.is_empty() && measure_styled(&format!("{out}…"), size, bold) > max_width {
            out.pop();
        }
        out.push('…');
    }
    out
}

fn collect_descendants(l: &Layout, idx: usize, out: &mut Vec<usize>) {
    let mut stack = vec![idx];
    let mut seen: HashSet<usize> = out.iter().copied().collect();
    seen.insert(idx);
    while let Some(i) = stack.pop() {
        for &child in &l.boxes[i].children {
            if seen.insert(child) {
                out.push(child);
                stack.push(child);
            }
        }
    }
}

/// `draw_box` paints every box unclipped, so clipping is applied to the
/// produced geometry: descendants are shrunk to the clip rect and run text is
/// trimmed. `overflow:auto/scroll` is deliberately left untouched.
fn parse_transform(value: &str) -> Matrix {
    let value = value.to_ascii_lowercase();
    let mut matrix = Matrix::identity();
    for part in value.split(')') {
        let Some((name, args)) = part.split_once('(') else { continue };
        let numbers: Vec<f32> = args.split(|c: char| c == ',' || c.is_whitespace())
            .filter_map(|v| v.trim().trim_end_matches("px").trim_end_matches("deg").parse().ok())
            .collect();
        let step = match name.trim() {
            "translate" => Matrix { e: numbers.first().copied().unwrap_or(0.0), f: numbers.get(1).copied().unwrap_or(0.0), ..Matrix::identity() },
            "translatex" => Matrix { e: numbers.first().copied().unwrap_or(0.0), ..Matrix::identity() },
            "translatey" => Matrix { f: numbers.first().copied().unwrap_or(0.0), ..Matrix::identity() },
            "scale" => Matrix { a: numbers.first().copied().unwrap_or(1.0), d: numbers.get(1).copied().unwrap_or_else(|| numbers.first().copied().unwrap_or(1.0)), ..Matrix::identity() },
            "scalex" => Matrix { a: numbers.first().copied().unwrap_or(1.0), ..Matrix::identity() },
            "scaley" => Matrix { d: numbers.first().copied().unwrap_or(1.0), ..Matrix::identity() },
            "rotate" => {
                let angle = numbers.first().copied().unwrap_or(0.0).to_radians();
                let (s, c) = (angle.sin(), angle.cos());
                Matrix { a: c, b: s, c: -s, d: c, ..Matrix::identity() }
            }
            "skewx" => Matrix { c: numbers.first().copied().unwrap_or(0.0).to_radians().tan(), ..Matrix::identity() },
            "skewy" => Matrix { b: numbers.first().copied().unwrap_or(0.0).to_radians().tan(), ..Matrix::identity() },
            _ => Matrix::identity(),
        };
        matrix = matrix.mul(step);
    }
    matrix
}

fn transform_origin(value: &str, w: f32, h: f32) -> (f32, f32) {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let resolve = |part: Option<&&str>, size: f32| -> f32 {
        match part.copied().unwrap_or("50%") {
            "center" => size * 0.5,
            "left" | "top" => 0.0,
            "right" | "bottom" => size,
            p => {
                if let Some(px) = p.strip_suffix("px") { px.parse().unwrap_or(size * 0.5) }
                else if let Some(pct) = p.strip_suffix('%') {
                    pct.parse::<f32>().unwrap_or(50.0) / 100.0 * size
                } else { size * 0.5 }
            }
        }
    };
    (resolve(parts.first(), w), resolve(parts.get(1), h))
}

fn anchor_value(raw: &str) -> Option<(String, f32)> {
    let start = raw.find("anchor(")?;
    let inner = &raw[start + 7..];
    let end = inner.find(')')?;
    let parts: Vec<&str> = inner[..end].split(',').map(str::trim).collect();
    let edge = parts.first()?.to_string();
    let offset = parts.get(1)
        .and_then(|v| v.trim_end_matches("px").parse::<f32>().ok())
        .unwrap_or(0.0);
    Some((edge, offset))
}

fn apply_anchors(l: &mut Layout, dom: &Dom, sheets: &[Stylesheet]) {
    let mut jobs = Vec::new();
    for (i, b) in l.boxes.iter().enumerate() {
        let Some(node) = b.node else { continue };
        let Some(target_name) = declared_string(dom, sheets, node, "position-anchor") else { continue };
        let target_name = target_name.trim_start_matches("--").to_string();
        let target = l.boxes.iter().enumerate().find(|(_, candidate)| {
            candidate.node.is_some_and(|n| declared_string(dom, sheets, n, "anchor-name")
                .map(|v| v.trim_start_matches("--") == target_name)
                .unwrap_or(false))
        }).map(|(idx, _)| idx);
        for side in ["top", "left", "bottom", "right"] {
            let raw = declared_string(dom, sheets, node, side).unwrap_or_default();
            if let Some((edge, offset)) = anchor_value(&raw) {
                jobs.push((i, target, side.to_string(), edge, offset));
            }
        }
    }
    for (idx, target, side, edge, offset) in jobs {
        let Some(t) = target else { continue };
        let (tx, ty, tw, th) = (l.boxes[t].x, l.boxes[t].y, l.boxes[t].width, l.boxes[t].height);
        let old_x = l.boxes[idx].x;
        let old_y = l.boxes[idx].y;
        let mut subtree = vec![idx];
        collect_descendants(l, idx, &mut subtree);
        let mut run_indices = Vec::new();
        for i in &subtree { run_indices.extend(l.boxes[*i].runs.iter().copied()); }
        run_indices.sort_unstable();
        run_indices.dedup();
        let Some(node) = l.boxes[idx].node else { continue };
        l.anchors.push(AnchorRequest {
            node, name: declared_string(dom, sheets, node, "position-anchor")
                .unwrap_or_default(),
            target: l.boxes[t].node, edge: edge.clone(),
            x: l.boxes[idx].x, y: l.boxes[idx].y,
            width: l.boxes[idx].width, height: l.boxes[idx].height,
        });
        match (side.as_str(), edge.as_str()) {
            ("top", "bottom") => l.boxes[idx].y = ty + th + offset,
            ("top", "top") => l.boxes[idx].y = ty + offset,
            ("bottom", "top") => l.boxes[idx].y = ty - l.boxes[idx].height - offset,
            ("bottom", "bottom") => l.boxes[idx].y = ty + th - l.boxes[idx].height - offset,
            ("left", "right") => l.boxes[idx].x = tx + tw + offset,
            ("left", "left") => l.boxes[idx].x = tx + offset,
            ("right", "left") => l.boxes[idx].x = tx - l.boxes[idx].width - offset,
            ("right", "right") => l.boxes[idx].x = tx + tw - l.boxes[idx].width - offset,
            _ => {}
        }
        let dx = l.boxes[idx].x - old_x;
        let dy = l.boxes[idx].y - old_y;
        for i in subtree {
            if i != idx { l.boxes[i].x += dx; l.boxes[i].y += dy; }
        }
        for ri in run_indices { l.runs[ri].x += dx; l.runs[ri].y += dy; }
    }
}

fn apply_transforms(l: &mut Layout, dom: &Dom, sheets: &[Stylesheet]) {
    let mut jobs = Vec::new();
    for (i, b) in l.boxes.iter().enumerate() {
        if let Some(node) = b.node {
            if let Some(raw) = declared_string(dom, sheets, node, "transform") {
                let origin = transform_origin(
                    &declared_string(dom, sheets, node, "transform-origin").unwrap_or_default(),
                    b.width, b.height);
                jobs.push((i, parse_transform(&raw), origin));
            }
        }
    }
    for (idx, matrix, (ox, oy)) in jobs {
        let (ox, oy) = (l.boxes[idx].x + ox, l.boxes[idx].y + oy);
        let around = Matrix { e: ox, f: oy, ..Matrix::identity() }
            .mul(matrix)
            .mul(Matrix { e: -ox, f: -oy, ..Matrix::identity() });
        l.transforms.push(TransformRequest {
            node: l.boxes[idx].node.unwrap(), box_idx: idx, matrix: around,
            origin_x: ox, origin_y: oy,
        });
        let mut subtree = vec![idx];
        collect_descendants(l, idx, &mut subtree);
        let mut run_indices = Vec::new();
        for i in &subtree { run_indices.extend(l.boxes[*i].runs.iter().copied()); }
        run_indices.sort_unstable();
        run_indices.dedup();
        for i in subtree {
            let b = &mut l.boxes[i];
            let (old_w, old_h) = (b.width, b.height);
            let cx = b.x + old_w * 0.5;
            let cy = b.y + old_h * 0.5;
            let (nx, ny) = around.apply(cx, cy);
            b.width = (old_w * around.a.abs() + old_h * around.c.abs()).max(0.0);
            b.height = (old_w * around.b.abs() + old_h * around.d.abs()).max(0.0);
            b.x = nx - b.width * 0.5;
            b.y = ny - b.height * 0.5;
        }
        for ri in run_indices {
            let r = &mut l.runs[ri];
            let (nx, ny) = around.apply(r.x, r.y);
            r.width *= around.a.abs().max(0.1);
            r.x = nx;
            r.y = ny;
        }
    }
}

fn apply_clipping(l: &mut Layout, dom: &Dom, sheets: &[Stylesheet]) {
    // A cover image is sized larger than its slot; clip it to the parent box.
    for i in 0..l.boxes.len() {
        let Some(node) = l.boxes[i].node else { continue };
        if declared_string(dom, sheets, node, "object-fit").as_deref() != Some("cover") { continue; }
        let (cx, cy) = (l.boxes[i].x + l.boxes[i].width * 0.5, l.boxes[i].y + l.boxes[i].height * 0.5);
        let parent = l.boxes.iter().enumerate()
            .filter(|(j, p)| *j != i && p.width > 0.0 && p.height > 0.0
                && p.x <= cx && cy <= p.y + p.height && p.x + p.width >= cx && p.y <= cy)
            .min_by(|(_, a), (_, b)| ((a.width * a.height) as i64).cmp(&((b.width * b.height) as i64)))
            .map(|(j, _)| j);
        let Some(parent) = parent else { continue; };
        let p = &l.boxes[parent];
        let x0 = p.x + p.style.padding.left + p.style.border_width.left;
        let y0 = p.y + p.style.padding.top + p.style.border_width.top;
        let x1 = p.x + p.width - p.style.padding.right - p.style.border_width.right;
        let y1 = p.y + p.height - p.style.padding.bottom - p.style.border_width.bottom;
        let b = &mut l.boxes[i];
        let nx0 = b.x.max(x0);
        let ny0 = b.y.max(y0);
        let nx1 = (b.x + b.width).min(x1);
        let ny1 = (b.y + b.height).min(y1);
        if nx1 > nx0 && ny1 > ny0 {
            b.x = nx0; b.y = ny0; b.width = nx1 - nx0; b.height = ny1 - ny0;
        }
    }

    let mut clips: Vec<(usize, f32, f32, f32, f32)> = Vec::new();
    for (i, b) in l.boxes.iter().enumerate() {
        if b.node.is_some_and(|n| declared_string(dom, sheets, n, "overflow").as_deref() == Some("hidden"))
            && b.width > 0.0 && b.height > 0.0 {
            clips.push((i, b.x, b.y, b.x + b.width, b.y + b.height));
        }
    }
    clips.sort_by_key(|c| {
        let c = *c;
        ((c.3 - c.1) * (c.4 - c.2)) as i64
    });
    for (clip_idx, x0, y0, x1, y1) in clips {
        let mut descendants = Vec::new();
        collect_descendants(l, clip_idx, &mut descendants);
        for i in &descendants {
            let b = &mut l.boxes[*i];
            if b.width <= 0.0 || b.height <= 0.0 { continue; }
            let bx1 = b.x + b.width;
            let by1 = b.y + b.height;
            if b.x >= x1 || bx1 <= x0 || b.y >= y1 || by1 <= y0 {
                b.width = 0.0; b.height = 0.0; b.style.background = 0;
                b.style.border_width = Edge::default();
                continue;
            }
            let nx0 = b.x.max(x0);
            let ny0 = b.y.max(y0);
            let nx1 = bx1.min(x1);
            let ny1 = by1.min(y1);
            if nx1 > nx0 && ny1 > ny0 {
                b.x = nx0; b.y = ny0; b.width = nx1 - nx0; b.height = ny1 - ny0;
            }
        }
        let mut run_indices: Vec<usize> = l.boxes[clip_idx].runs.clone();
        for i in &descendants { run_indices.extend(l.boxes[*i].runs.iter().copied()); }
        run_indices.sort_unstable();
        run_indices.dedup();
        let ellipsis = l.boxes[clip_idx].node
            .is_some_and(|n| declared_string(dom, sheets, n, "text-overflow").as_deref() == Some("ellipsis"));
        let mut dropped_any = false;
        for ri in &run_indices {
            let r = &mut l.runs[*ri];
            if r.text.is_empty() { continue; }
            let rx1 = r.x + r.width;
            let ry1 = r.y + r.height;
            if r.x >= x1 || rx1 <= x0 || r.y >= y1 || ry1 <= y0 || r.y < y0 {
                r.text.clear();
                dropped_any = true;
                continue;
            }
            let available = (x1 - r.x.max(x0)).max(0.0);
            if r.width > available {
                if r.width > available + 0.1 { dropped_any = true; }
                r.text = fit_text(&r.text, r.style.font_size, r.style.font_weight >= 600, available, false);
                r.width = measure_styled(&r.text, r.style.font_size, r.style.font_weight >= 600);
            }
        }
        if ellipsis && dropped_any {
            for ri in run_indices.iter().rev() {
                let r = &mut l.runs[*ri];
                if r.text.trim().is_empty() { continue; }
                let available = (x1 - r.x.max(x0)).max(0.0);
                let fs = r.style.font_size;
                let bold = r.style.font_weight >= 600;
                let mark_w = measure_styled("…", fs, bold);
                let mut base = r.text.clone();
                while !base.is_empty() && measure_styled(&base, fs, bold) + mark_w > available {
                    base.pop();
                }
                r.text = format!("{base}…");
                r.width = measure_styled(&r.text, fs, bold);
                break;
            }
        }
    }
}

fn scale_alpha(color: u32, factor: f32) -> u32 {
    let a = ((color >> 24) as f32 * factor.clamp(0.0, 1.0)).round() as u32;
    (color & 0x00ff_ffff) | (a << 24)
}

/// Replace a solid border with thin rectangles so dashed/dotted outlines
/// survive `draw_box`, which only knows how to paint solid rectangles.
fn emit_dashed_border(l: &mut Layout, x: f32, y: f32, w: f32, h: f32, color: u32, dotted: bool, thickness: f32) {
    let t = thickness.max(1.0);
    let segment = if dotted { t } else { t * 3.0 };
    let gap = if dotted { t } else { t * 2.0 };
    let step = segment + gap;
    let mut style = ComputedStyle::default();
    style.display = Display::None;
    style.background = color;
    let mut push = |bx: f32, by: f32, bw: f32, bh: f32| {
        if bw <= 0.0 || bh <= 0.0 { return; }
        l.push_box(Box {
            node: None, x: bx, y: by, width: bw, height: bh,
            style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
        });
    };
    let mut px = 0.0;
    while px < w {
        let len = segment.min(w - px);
        push(x + px, y, len, t);
        push(x + px, y + h - t, len, t);
        px += step;
    }
    let mut py = t;
    while py < h - t {
        let len = segment.min(h - t - py);
        push(x, y + py, t, len);
        push(x + w - t, y + py, t, len);
        py += step;
    }
}

fn parse_css_color(value: &str) -> Option<u32> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() == 3 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            let expanded: String = hex.chars().flat_map(|c| [c, c]).collect();
            return parse_color(&format!("#{expanded}"));
        }
    }
    if let Some(inner) = value.strip_prefix("color-mix(").and_then(|v| v.strip_suffix(')')) {
        let comma = inner.find(',')?;
        let parts: Vec<&str> = inner[comma + 1..].split(',').collect();
        let mut mixed: Vec<(u32, f32)> = Vec::new();
        for part in &parts {
            let tokens: Vec<&str> = part.split_whitespace().collect();
            if tokens.is_empty() { continue; }
            let color = parse_css_color(tokens[0])?;
            let weight = tokens.get(1)
                .and_then(|v| v.trim_end_matches('%').parse::<f32>().ok())
                .unwrap_or(50.0);
            mixed.push((color, weight));
        }
        if mixed.len() >= 2 {
            let total: f32 = mixed.iter().map(|(_, w)| w).sum();
            let channels: Vec<[u8; 4]> = mixed.iter().map(|(c, _)| ferrum_render::rgba(*c)).collect();
            let mut out = [0u8; 4];
            for ch in 0..4 {
                let value: f32 = mixed.iter().enumerate()
                    .map(|(i, (_, w))| channels[i][ch] as f32 * w / total).sum();
                out[ch] = value.round().clamp(0.0, 255.0) as u8;
            }
            return Some((out[3] as u32) << 24 | (out[0] as u32) << 16
                | (out[1] as u32) << 8 | out[2] as u32);
        }
    }
    if let Some(inner) = value.strip_prefix("hsl(").and_then(|v| v.strip_suffix(')')) {
        let parts: Vec<f32> = inner.split(|c: char| c == ',' || c.is_whitespace())
            .filter_map(|p| p.trim_end_matches('%').parse().ok()).collect();
        if parts.len() >= 3 {
            let (h, s, l) = (parts[0] / 360.0, parts[1] / 100.0, parts[2] / 100.0);
            let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
            let x = chroma * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
            let m = l - chroma * 0.5;
            let (r, g, b) = if h < 1.0 / 6.0 { (chroma, x, 0.0) }
                else if h < 1.0 / 3.0 { (x, chroma, 0.0) }
                else if h < 0.5 { (0.0, chroma, x) }
                else if h < 2.0 / 3.0 { (0.0, x, chroma) }
                else if h < 5.0 / 6.0 { (x, 0.0, chroma) }
                else { (chroma, 0.0, x) };
            let ch = |v: f32| -> u32 { ((v + m) * 255.0).round().clamp(0.0, 255.0) as u32 };
            return Some(0xff00_0000 | (ch(r) << 16) | (ch(g) << 8) | ch(b));
        }
    }
    parse_color(value)
}

fn inset_shadow(value: &str) -> Option<(f32, f32, f32, u32)> {
    parse_shadow(value.trim().strip_prefix("inset")?.trim())
}

fn parse_shadow(value: &str) -> Option<(f32, f32, f32, u32)> {
    let mut nums = Vec::new();
    let mut color = None;
    for token in value.split_whitespace() {
        if let Some(px) = token.trim_end_matches("px").parse::<f32>().ok() {
            if token.ends_with("px") || px.fract() == 0.0 { nums.push(px); }
        } else if let Some(c) = parse_css_color(token.trim_end_matches(';')) {
            color = Some(c);
        }
    }
    if nums.is_empty() { return None; }
    Some((
        nums.first().copied().unwrap_or(0.0),
        nums.get(1).copied().unwrap_or(0.0),
        nums.get(2).copied().unwrap_or(0.0),
        color.unwrap_or(0x6600_0000),
    ))
}

fn lerp_color(a: u32, b: u32, k: f32) -> u32 {
    let ca = ferrum_render::rgba(a);
    let cb = ferrum_render::rgba(b);
    let mix = |i: usize| -> u8 { (ca[i] as f32 * (1.0 - k) + cb[i] as f32 * k).round() as u8 };
    (mix(3) as u32) << 24 | (mix(0) as u32) << 16 | (mix(1) as u32) << 8 | mix(2) as u32
}

fn parse_gradient(value: &str) -> Option<(bool, Vec<(f32, u32)>)> {
    let inner = value.trim().strip_prefix("linear-gradient(")?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 2 { return None; }
    let head = parts[0].trim().to_ascii_lowercase();
    let horizontal = head.contains("to right") || head.contains("to left")
        || head == "90deg" || head == "270deg";
    let mut stops = Vec::new();
    let last = parts.len() - 2;
    for (i, part) in parts[1..].iter().enumerate() {
        let (color, position) = match part.rfind(' ') {
            Some(at) => (part[..at].trim(), part[at + 1..].trim()),
            None => (part.trim(), ""),
        };
        let pos = position.strip_suffix('%')
            .and_then(|v| v.parse::<f32>().ok())
            .map(|n| (n / 100.0).clamp(0.0, 1.0))
            .unwrap_or(if last == 0 { 0.0 } else { i as f32 / last as f32 });
        if let Some(c) = parse_css_color(color) { stops.push((pos, c)); }
    }
    if stops.is_empty() { None } else { Some((horizontal, stops)) }
}

fn svg_attr<'a>(dom: &'a Dom, node: NodeId, name: &str) -> Option<&'a str> {
    if let Some(v) = dom.attr(node, name) { return Some(v); }
    let lower = name.to_ascii_lowercase();
    if lower == name { None } else { dom.attr(node, &lower) }
}

fn node_by_id(dom: &Dom, id: &str) -> Option<NodeId> {
    dom.by_id(id)
}

fn svg_num(dom: &Dom, node: NodeId, name: &str, default: f32) -> f32 {
    svg_attr(dom, node, name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn svg_color(value: Option<&str>, default: u32) -> u32 {
    match value {
        None => default,
        Some(v) if v == "none" || v == "transparent" => 0,
        Some(v) => parse_css_color(v).unwrap_or(default),
    }
}

fn svg_points(value: &str) -> Vec<(f32, f32)> {
    let numbers: Vec<f32> = value.split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|p| p.parse().ok()).collect();
    numbers.chunks_exact(2).map(|p| (p[0], p[1])).collect()
}

fn emit_svg_line(l: &mut Layout, x0: f32, y0: f32, x1: f32, y1: f32, color: u32, thickness: f32) {
    if (color >> 24) == 0 { return; }
    let steps = ((x1 - x0).abs()).max((y1 - y0).abs()).ceil().max(1.0) as usize;
    let t = thickness.round().max(1.0) as usize;
    let mut style = ComputedStyle::default();
    style.display = Display::None;
    style.background = color;
    for i in 0..=steps {
        let x = (x0 + (x1 - x0) * i as f32 / steps as f32).round() as i32;
        let y = (y0 + (y1 - y0) * i as f32 / steps as f32).round() as i32;
        l.push_box(Box {
            node: None, x: x as f32 - t as f32 * 0.5, y: y as f32 - t as f32 * 0.5,
            width: t as f32, height: t as f32, style: style.clone(),
            children: Vec::new(), runs: Vec::new(), z_index: 0,
        });
    }
}

#[derive(Clone, Copy)]
struct SvgCtx {
    base_x: f32, base_y: f32, vx: f32, vy: f32,
    scale_x: f32, scale_y: f32,
    mul: f32, off_x: f32, off_y: f32,
}

impl SvgCtx {
    fn map(&self, px: f32, py: f32) -> (f32, f32) {
        let x = px * self.mul + self.off_x;
        let y = py * self.mul + self.off_y;
        (self.base_x + (x - self.vx) * self.scale_x,
         self.base_y + (y - self.vy) * self.scale_y)
    }
}

fn collect_svg(
    l: &mut Layout, dom: &Dom, node: NodeId, x: f32, y: f32, w: f32, h: f32,
) {
    let view: Vec<f32> = svg_attr(dom, node, "viewBox").unwrap_or("")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|v| v.parse().ok()).collect();
    let (vx, vy, vw, vh) = if view.len() == 4 {
        (view[0], view[1], view[2].max(1.0), view[3].max(1.0))
    } else { (0.0, 0.0, w.max(1.0), h.max(1.0)) };
    let ctx = SvgCtx {
        base_x: x, base_y: y, vx, vy,
        scale_x: w / vw, scale_y: h / vh,
        mul: 1.0, off_x: 0.0, off_y: 0.0,
    };
    collect_svg_nodes(l, dom, node, &ctx, 0);
}

fn collect_svg_nodes(l: &mut Layout, dom: &Dom, node: NodeId, ctx: &SvgCtx, depth: usize) {
    if depth >= ctx_options().max_depth { return; }
    let map = |px: f32, py: f32| ctx.map(px, py);
    let scale_x = ctx.scale_x * ctx.mul;
    let scale_y = ctx.scale_y * ctx.mul;
    for child in dom.children(node) {
        let Some(tag) = dom.tag(child) else { continue };
        if tag == "defs" || tag == "symbol" {
            collect_svg_nodes(l, dom, child, ctx, depth + 1);
            continue;
        }
        if tag.eq_ignore_ascii_case("foreignObject") {
            let fx = svg_num(dom, child, "x", 0.0);
            let fy = svg_num(dom, child, "y", 0.0);
            let fw = svg_num(dom, child, "width", 0.0);
            let fh = svg_num(dom, child, "height", 0.0);
            let (ax, ay) = map(fx, fy);
            l.foreign_objects.push(SvgForeignObject {
                node: child, x: ax, y: ay,
                width: fw * ctx.scale_x * ctx.mul, height: fh * ctx.scale_y * ctx.mul,
            });
            let mut style = ComputedStyle::default();
            style.display = Display::None;
            style.border_width = Edge { top: 1.0, right: 1.0, bottom: 1.0, left: 1.0 };
            style.border_color = 0xff999999;
            l.push_box(Box {
                node: Some(child), x: ax, y: ay,
                width: fw * ctx.scale_x * ctx.mul, height: fh * ctx.scale_y * ctx.mul,
                style, children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
            continue;
        }
        if matches!(tag.to_ascii_lowercase().as_str(), "pattern" | "mask" | "filter") {
            l.svg_paints.push(SvgPaintRequest {
                node: child, kind: tag.to_ascii_lowercase(),
                id: svg_attr(dom, child, "id").unwrap_or("").to_string(),
            });
            collect_svg_nodes(l, dom, child, ctx, depth + 1);
            continue;
        }
        if tag.eq_ignore_ascii_case("linearGradient") || tag.eq_ignore_ascii_case("radialGradient") {
            let id = svg_attr(dom, child, "id").unwrap_or("").to_string();
            let mut stops = Vec::new();
            for stop in dom.children(child) {
                if dom.tag(stop) != Some("stop") { continue; }
                let offset = svg_attr(dom, stop, "offset")
                    .and_then(|v| v.trim_end_matches('%').parse::<f32>().ok())
                    .map(|n| n / 100.0)
                    .unwrap_or(0.0);
                let color = svg_color(svg_attr(dom, stop, "stop-color"), 0xff000000);
                stops.push((offset, color));
            }
            l.svg_gradients.push(SvgGradientRequest {
                node: child, id, radial: tag.eq_ignore_ascii_case("radialGradient"), stops,
            });
            continue;
        }
        if let Some(fill) = svg_attr(dom, child, "fill") {
            if let Some(id) = fill.strip_prefix("url(#").and_then(|v| v.strip_suffix(')')) {
                l.svg_fill_links.push(SvgFillLink { node: child, gradient_id: id.to_string() });
            }
        }
        if tag == "image" {
            let href = svg_attr(dom, child, "href")
                .or_else(|| svg_attr(dom, child, "xlink:href"))
                .unwrap_or("").to_string();
            let sx = svg_num(dom, child, "x", 0.0);
            let sy = svg_num(dom, child, "y", 0.0);
            let sw = svg_num(dom, child, "width", 0.0);
            let sh = svg_num(dom, child, "height", 0.0);
            let (ax, ay) = map(sx, sy);
            l.svg_images.push(SvgImageRequest {
                node: child, x: ax, y: ay,
                width: sw * ctx.scale_x * ctx.mul, height: sh * ctx.scale_y * ctx.mul,
                href,
            });
            let mut style = ComputedStyle::default();
            style.display = Display::None;
            style.border_width = Edge { top: 1.0, right: 1.0, bottom: 1.0, left: 1.0 };
            style.border_color = 0xff999999;
            l.push_box(Box {
                node: Some(child), x: ax, y: ay,
                width: sw * ctx.scale_x * ctx.mul, height: sh * ctx.scale_y * ctx.mul,
                style, children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
            continue;
        }
        if tag == "use" {
            let href = svg_attr(dom, child, "href")
                .or_else(|| svg_attr(dom, child, "xlink:href"))
                .unwrap_or("");
            let target = href.strip_prefix('#').and_then(|id| node_by_id(dom, id));
            let (ax, ay) = map(svg_num(dom, child, "x", 0.0), svg_num(dom, child, "y", 0.0));
            l.svg_uses.push(SvgUseRequest {
                node: child, target,
                target_tag: target.and_then(|t| dom.tag(t).map(str::to_string)),
                x: ax, y: ay,
            });
            continue;
        }
        if tag == "g" {
            let m = parse_transform(svg_attr(dom, child, "transform").unwrap_or(""));
            let mut child_ctx = *ctx;
            child_ctx.mul *= m.a.abs().max(0.01);
            child_ctx.off_x += m.e * ctx.mul;
            child_ctx.off_y += m.f * ctx.mul;
            collect_svg_nodes(l, dom, child, &child_ctx, depth + 1);
            continue;
        }
        let fill = svg_color(svg_attr(dom, child, "fill"), 0xff000000);
        let stroke = svg_color(svg_attr(dom, child, "stroke"), 0);
        let sw = svg_num(dom, child, "stroke-width", 1.0) * scale_x.max(1.0);
        let primitive = match tag {
            "rect" => {
                let rx = svg_num(dom, child, "x", 0.0);
                let ry = svg_num(dom, child, "y", 0.0);
                let rw = svg_num(dom, child, "width", 0.0);
                let rh = svg_num(dom, child, "height", 0.0);
                let (ax, ay) = map(rx, ry);
                let mut style = ComputedStyle::default();
                style.display = Display::None;
                style.background = fill;
                if (fill >> 24) != 0 {
                    l.push_box(Box {
                        node: Some(child), x: ax, y: ay, width: rw * scale_x, height: rh * scale_y,
                        style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                }
                if (stroke >> 24) != 0 {
                    let mut border = style.clone();
                    border.background = 0;
                    border.border_width = Edge { top: sw, right: sw, bottom: sw, left: sw };
                    border.border_color = stroke;
                    l.push_box(Box {
                        node: None, x: ax, y: ay, width: rw * scale_x, height: rh * scale_y,
                        style: border, children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                }
                Some(SvgPrimitive::Rect {
                    x: rx, y: ry, width: rw, height: rh,
                    rx: svg_num(dom, child, "rx", 0.0), ry: svg_num(dom, child, "ry", 0.0),
                    fill, stroke, stroke_width: sw,
                })
            }
            "circle" | "ellipse" => {
                let cx = svg_num(dom, child, "cx", 0.0);
                let cy = svg_num(dom, child, "cy", 0.0);
                let rx = svg_num(dom, child, "r", svg_num(dom, child, "rx", 0.0));
                let ry = if tag == "circle" { rx } else { svg_num(dom, child, "ry", 0.0) };
                let (ax, ay) = map(cx, cy);
                if (fill >> 24) != 0 && rx > 0.0 && ry > 0.0 {
                    let mut style = ComputedStyle::default();
                    style.display = Display::None;
                    style.background = fill;
                    let half_h = (ry * scale_y).round() as i32;
                    for dy in -half_h..=half_h {
                        let ratio = 1.0 - (dy as f32 / half_h.max(1) as f32).powi(2);
                        if ratio <= 0.0 { continue; }
                        let half = (rx * scale_x * ratio.sqrt()).round() as i32;
                        l.push_box(Box {
                            node: None, x: ax.round() as f32 - half as f32, y: ay.round() as f32 + dy as f32,
                            width: (half * 2 + 1).max(1) as f32, height: 1.0, style: style.clone(),
                            children: Vec::new(), runs: Vec::new(), z_index: 0,
                        });
                    }
                }
                if tag == "circle" {
                    Some(SvgPrimitive::Circle { cx, cy, r: rx, fill, stroke, stroke_width: sw })
                } else {
                    Some(SvgPrimitive::Ellipse { cx, cy, rx, ry, fill, stroke, stroke_width: sw })
                }
            }
            "line" | "polyline" | "polygon" => {
                let points = if tag == "line" {
                    vec![(svg_num(dom, child, "x1", 0.0), svg_num(dom, child, "y1", 0.0)),
                         (svg_num(dom, child, "x2", 0.0), svg_num(dom, child, "y2", 0.0))]
                } else {
                    svg_points(svg_attr(dom, child, "points").unwrap_or(""))
                };
                let color = if (stroke >> 24) != 0 { stroke } else { fill };
                for pair in points.windows(2) {
                    let (ax, ay) = map(pair[0].0, pair[0].1);
                    let (bx, by) = map(pair[1].0, pair[1].1);
                    emit_svg_line(l, ax, ay, bx, by, color, sw.max(1.0));
                }
                if tag == "line" {
                    Some(SvgPrimitive::Line {
                        x1: points[0].0, y1: points[0].1,
                        x2: points[1].0, y2: points[1].1, stroke, stroke_width: sw,
                    })
                } else if tag == "polyline" {
                    Some(SvgPrimitive::Polyline { points, stroke, stroke_width: sw })
                } else {
                    Some(SvgPrimitive::Polygon { points, fill, stroke, stroke_width: sw })
                }
            }
            "path" => {
                let d = svg_attr(dom, child, "d").unwrap_or("");
                let numbers: Vec<f32> = d.split(|c: char| c == ',' || c.is_whitespace()
                        || c.is_ascii_alphabetic())
                    .filter_map(|v| v.parse().ok()).collect();
                let points: Vec<(f32, f32)> = numbers.chunks_exact(2)
                    .map(|p| (p[0], p[1])).collect();
                let ink = if (stroke >> 24) != 0 { stroke } else { fill };
                for pair in points.windows(2) {
                    let (ax, ay) = map(pair[0].0, pair[0].1);
                    let (bx, by) = map(pair[1].0, pair[1].1);
                    emit_svg_line(l, ax, ay, bx, by, ink, sw.max(1.0));
                }
                if d.contains('Z') || d.contains('z') {
                    if let (Some(first), Some(last)) = (points.first(), points.last()) {
                        let (ax, ay) = map(first.0, first.1);
                        let (bx, by) = map(last.0, last.1);
                        emit_svg_line(l, bx, by, ax, ay, ink, sw.max(1.0));
                    }
                }
                Some(SvgPrimitive::Path {
                    d: d.to_string(), fill, stroke, stroke_width: sw,
                })
            }
            "text" => {
                let tx = svg_num(dom, child, "x", 0.0);
                let ty = svg_num(dom, child, "y", 0.0);
                let font_size = (svg_num(dom, child, "font-size", 16.0) * ctx.mul).max(1.0);
                let content = dom.text_content(child).trim().to_string();
                let (ax, ay) = map(tx, ty);
                let style = ComputedStyle { font_size, color: fill, ..ComputedStyle::default() };
                let w = measure_styled(&content, font_size, false);
                l.runs.push(Run {
                    text: content.clone(), x: ax, y: ay - font_size,
                    width: w, height: font_size, style, node: child,
                });
                l.svg_texts.push(SvgText {
                    node: child, x: tx, y: ty, font_size, fill, text: content,
                });
                None
            }
            _ => None,
        };
        if let Some(primitive) = primitive {
            l.svg_shapes.push(SvgShape {
                node: child, x: ctx.base_x, y: ctx.base_y, scale_x, scale_y, primitive,
            });
        }
    }
}

fn len_str(value: &str, base: f32) -> Option<f32> {
    ferrum_css::eval_length(value.trim(), base, 800.0)
}

fn pseudo_rule(dom: &Dom, sheets: &[Stylesheet], node: NodeId, pseudo: &str) -> Option<Vec<(String, String)>> {
    let suffix = format!("::{pseudo}");
    for sheet in sheets {
        for rule in &sheet.rules {
            if let Some(base) = rule.selector.strip_suffix(&suffix) {
                if dom.matches(node, base) { return Some(rule.declarations.clone()); }
            }
        }
    }
    None
}

fn apply_counter_decls(decls: &[(String, String)], counters: &mut HashMap<String, i32>) {
    for (key, value) in decls {
        let parts: Vec<&str> = value.split_whitespace().collect();
        match key.as_str() {
            "counter-reset" => {
                let mut i = 0;
                while i < parts.len() {
                    let name = parts[i].trim_end_matches(';');
                    let amount = parts.get(i + 1).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                    counters.insert(name.to_string(), amount);
                    i += if parts.get(i + 1).is_some_and(|v| v.parse::<i32>().is_ok()) { 2 } else { 1 };
                }
            }
            "counter-increment" => {
                let mut i = 0;
                while i < parts.len() {
                    let name = parts[i].trim_end_matches(';');
                    let amount = parts.get(i + 1).and_then(|v| v.parse::<i32>().ok()).unwrap_or(1);
                    *counters.entry(name.to_string()).or_insert(0) += amount;
                    i += if parts.get(i + 1).is_some_and(|v| v.parse::<i32>().is_ok()) { 2 } else { 1 };
                }
            }
            _ => {}
        }
    }
}

fn collect_counter_values(
    dom: &Dom, sheets: &[Stylesheet], node: NodeId,
    counter_rules: &[(usize, usize)],
    content_rules: &[(usize, usize)],
    counters: &mut HashMap<String, i32>,
    out: &mut HashMap<NodeId, HashMap<String, i32>>,
) {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if !counter_rules.is_empty() {
            let mut decls: Vec<(String, String)> = Vec::new();
            for &(si, ri) in counter_rules {
                let rule = &sheets[si].rules[ri];
                if !rule.container.as_deref().map_or(true, |c|
                    container_matches(c, ACTIVE_CONTAINER_WIDTH.get())) { continue; }
                if rule_matches_cached(dom, n, si, ri, &rule.selector, advanced_selector(&rule.selector)) {
                    decls.extend(rule.declarations.iter().cloned());
                }
            }
            apply_counter_decls(&decls, counters);
        }
        if let Some(inline) = dom.attr(n, "style") {
            apply_counter_decls(&ferrum_css::parse_declarations_public(inline), counters);
        }
        if dom.tag(n) == Some("li") {
            out.insert(n, counters.clone());
        } else {
            for &(si, ri) in content_rules {
                let rule = &sheets[si].rules[ri];
                if rule_matches_cached(dom, n, si, ri, &rule.selector, advanced_selector(&rule.selector)) {
                    out.insert(n, counters.clone());
                    break;
                }
            }
        }
        for child in dom.children(n).into_iter().rev() {
            stack.push(child);
        }
    }
}

fn resolve_counters(text: &str, values: &HashMap<String, i32>) -> String {
    let mut out = text.to_string();
    for (name, value) in values {
        out = out.replace(&format!("counter({name})"), &value.to_string());
    }
    out
}

fn pseudo_content(
    dom: &Dom, node: NodeId, decls: &[(String, String)], values: &HashMap<String, i32>,
) -> Option<String> {
    decls.iter().rev().find(|(k, _)| k == "content").and_then(|(_, v)| {
        let v = v.trim();
        let text = if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
            v[1..v.len() - 1].to_string()
        } else if v != "none" && v != "normal" {
            v.to_string()
        } else { return None; };
        let mut resolved = resolve_counters(&text, values);
        while let Some(start) = resolved.find("attr(") {
            let Some(rel) = resolved[start + 5..].find(')') else { break; };
            let name = resolved[start + 5..start + 5 + rel].trim();
            let value = dom.attr(node, name).unwrap_or("").to_string();
            resolved.replace_range(start..start + 5 + rel + 1, &value);
        }
        Some(resolved.replace('\'', "").replace('"', ""))
    })
}

fn pseudo_style(base: &ComputedStyle, decls: &[(String, String)]) -> ComputedStyle {
    let mut style = base.clone();
    for (k, v) in decls {
        match k.as_str() {
            "color" => { if let Some(c) = parse_css_color(v) { style.color = c; } }
            "background" | "background-color" => {
                if let Some(c) = parse_css_color(v) { style.background = c; }
            }
            "font-size" => { if let Some(n) = len_str(v, base.font_size) { style.font_size = n; } }
            "font-weight" => { style.font_weight = v.parse().unwrap_or(style.font_weight); }
            _ => {}
        }
    }
    style
}

fn extract_url(value: &str) -> Option<&str> {
    let value = value.trim();
    let inner = value.strip_prefix("url(")?.strip_suffix(')')?;
    Some(inner.trim().trim_matches('"').trim_matches('\''))
}

fn inset_len(dom: &Dom, sheets: &[Stylesheet], node: NodeId, side: &str, font_size: f32) -> Option<f32> {
    if let Some(v) = declared_len(dom, sheets, node, side, font_size) { return Some(v); }
    let shorthand = declared_string(dom, sheets, node, "inset")?;
    let parts: Vec<&str> = shorthand.split_whitespace().collect();
    if parts.is_empty() { return None; }
    let value = match (side, parts.len()) {
        (_, 1) => parts[0],
        ("top", 2 | 3) => parts[0],
        ("bottom", 2) => parts[0],
        ("bottom", 3) => parts[2],
        ("left" | "right", 2 | 3) => parts[1],
        ("bottom", 4) => parts[2],
        ("left", 4) => parts[3],
        ("right", 4) => parts[1],
        ("top", 4) => parts[0],
        _ => return None,
    };
    len_str(value, font_size)
}

fn aspect_height(dom: &Dom, sheets: &[Stylesheet], node: NodeId, width: f32) -> Option<f32> {
    let raw = declared_string(dom, sheets, node, "aspect-ratio")?;
    let mut parts = raw.split('/');
    let w = parts.next()?.trim().parse::<f32>().ok()?;
    let h = parts.next()?.trim().parse::<f32>().ok()?;
    if w <= 0.0 { None } else { Some(width * h / w) }
}

fn declared_percent(dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str) -> Option<f32> {
    declarations(dom, sheets, node).into_iter().rev()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.trim().strip_suffix('%')?.parse::<f32>().ok())
        .map(|n| n.clamp(0.0, 100.0))
}

fn declared_string(dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str) -> Option<String> {
    decl_get(dom, sheets, node, key).map(|v| v.trim().to_ascii_lowercase())
}

fn table_rows(dom: &Dom, node: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    for child in dom.children(node) {
        match dom.tag(child) {
            Some("tr") => rows.push(child),
            Some("thead" | "tbody" | "tfoot") => rows.extend(table_rows(dom, child)),
            _ => {}
        }
    }
    rows
}

fn row_cells(dom: &Dom, row: NodeId) -> Vec<NodeId> {
    dom.children(row).into_iter()
        .filter(|&c| matches!(dom.tag(c), Some("td" | "th")))
        .collect()
}

fn cell_span(dom: &Dom, node: NodeId, name: &str) -> usize {
    dom.attr(node, name)
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, 16)
}

struct CellPlacement {
    node: NodeId,
    row: usize,
    col: usize,
    row_span: usize,
    col_span: usize,
    style: ComputedStyle,
    intrinsic: f32,
    declared: f32,
}

fn layout_table(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId,
    style: &ComputedStyle, x: f32, y: f32, width: f32, parent_idx: usize,
) -> f32 {
    let caption_side = declared_string(dom, sheets, node, "caption-side").unwrap_or_default();
    let mut captions: Vec<(NodeId, String, ComputedStyle, f32)> = Vec::new();
    for child in dom.children(node) {
        if dom.tag(child) != Some("caption") { continue; }
        let text = collapse_ws(&dom.text_content(child));
        if text.is_empty() { continue; }
        let cs = child_style(dom, sheets, child, style);
        let w = measure_styled(&text, cs.font_size, cs.font_weight >= 600);
        captions.push((child, text, cs, w));
    }
    let mut table_y = y;
    if caption_side != "bottom" {
        for (_, _, cs, _) in &captions {
            let lh = line_height(cs);
            let _ = lh;
            table_y += lh + 4.0;
        }
    }
    let emit_captions = |l: &mut Layout, base_y: f32| {
        for (cid, text, cs, w) in &captions {
            let lh = line_height(cs);
            l.runs.push(Run {
                text: text.clone(), x: x + (width - w).max(0.0) * 0.5,
                y: base_y + (lh - cs.font_size) * 0.75,
                width: *w, height: lh, style: cs.clone(), node: *cid,
            });
        }
    };
    if caption_side != "bottom" { emit_captions(l, y); }

    let rows = table_rows(dom, node);
    let mut occupied: HashMap<(usize, usize), usize> = HashMap::new();
    let mut placements: Vec<CellPlacement> = Vec::new();
    let mut col_count = 1usize;

    for (ri, row) in rows.iter().enumerate() {
        let mut col = 0usize;
        for cell in row_cells(dom, *row) {
            while occupied.contains_key(&(ri, col)) { col += 1; }
            let row_span = cell_span(dom, cell, "rowspan");
            let col_span = cell_span(dom, cell, "colspan");
            for r in ri..ri + row_span {
                for c in col..col + col_span {
                    occupied.insert((r, c), placements.len());
                }
            }
            let cs = child_style(dom, sheets, cell, style);
            let text = collapse_ws(&dom.text_content(cell));
            let intrinsic = measure_styled(&text, cs.font_size, cs.font_weight >= 600)
                + cs.padding.horizontal() + cs.border_width.horizontal() + 12.0;
            let declared = declared_len(dom, sheets, cell, "width", cs.font_size).or(cs.width)
                .unwrap_or(intrinsic);
            col_count = col_count.max(col + col_span);
            placements.push(CellPlacement {
                node: cell, row: ri, col, row_span, col_span, style: cs,
                intrinsic, declared,
            });
            col += col_span;
        }
    }

    let fixed_layout = declared_string(dom, sheets, node, "table-layout").as_deref() == Some("fixed");
    let table_w = width.max(1.0);
    let mut desired = vec![0.0f32; col_count];
    for placement in &placements {
        let per_col = if fixed_layout {
            match declared_len(dom, sheets, placement.node, "width", placement.style.font_size)
                .or(placement.style.width) {
                Some(w) => w / placement.col_span as f32,
                None => 0.0,
            }
        } else {
            placement.declared.max(placement.intrinsic) / placement.col_span as f32
        };
        for c in placement.col..placement.col + placement.col_span {
            if c < col_count { desired[c] = desired[c].max(per_col); }
        }
    }
    if fixed_layout {
        let assigned: f32 = desired.iter().fold(0.0, |acc, v| acc + v);
        let zeros = desired.iter().filter(|v| **v <= 0.0).count();
        if zeros > 0 {
            let each = (table_w - assigned).max(0.0) / zeros as f32;
            for col in &mut desired { if *col <= 0.0 { *col = each; } }
        }
    } else {
        let total: f32 = desired.iter().fold(0.0, |acc, v| acc + v);
        if total > table_w && total > 0.0 {
            let scale = table_w / total;
            for col in &mut desired { *col *= scale; }
        } else if total < table_w {
            let extra = (table_w - total) / col_count as f32;
            for col in &mut desired { *col += extra; }
        }
    }

    let collapsed = declared_string(dom, sheets, node, "border-collapse").as_deref() == Some("collapse");
    let spacing = if collapsed { 0.0 } else {
        declared_len(dom, sheets, node, "border-spacing", style.font_size).unwrap_or(0.0).max(0.0)
    };
    let border_color = {
        let c = style.border_color;
        if (c >> 24) == 0 { 0xffb0_b0b0 } else { c }
    };

    struct CellPass {
        placement: usize,
        idx: usize,
        boxes: Range<usize>,
        runs: Range<usize>,
        shapes: Range<usize>,
        texts: Range<usize>,
        content_h: f32,
        chrome: f32,
        need: f32,
        valign: String,
    }

    // Lay the cells out once at a provisional y to learn their real content
    // height, then derive row heights and move the cells into place.
    let hide_empty = declared_string(dom, sheets, node, "empty-cells").as_deref() == Some("hide");
    let mut passes: Vec<CellPass> = Vec::new();
    for (pi, placement) in placements.iter().enumerate() {
        if hide_empty && dom.text_content(placement.node).trim().is_empty() { continue; }
        let mut cs = placement.style.clone();
        if dom.tag(placement.node) == Some("th") {
            cs.font_weight = cs.font_weight.max(700);
            if cs.text_align == "start" { cs.text_align = "center".into(); }
        }
        if collapsed { cs.border_width = Edge::default(); }
        let col_offset = desired.iter().take(placement.col).fold(0.0, |a, v| a + v)
            + spacing * placement.col as f32;
        let cell_w = desired.iter().skip(placement.col)
            .take(placement.col_span).fold(0.0, |a, v| a + v)
            + spacing * (placement.col_span - 1) as f32;
        let cell_x = x + col_offset;
        let box_start = l.boxes.len();
        let run_start = l.runs.len();
        let shape_start = l.svg_shapes.len();
        let text_start = l.svg_texts.len();
        let idx = l.push_box(Box {
            node: Some(placement.node), x: cell_x, y: table_y,
            width: cell_w.max(1.0), height: 1.0,
            style: cs.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
        });
        l.boxes[parent_idx].children.push(idx);
        let (content_h, _) = layout_children(l, dom, sheets, placement.node,
            cell_x, table_y, cell_w, idx, None, 1);
        let chrome = cs.padding.vertical() + cs.border_width.vertical();
        let estimated = (placement.intrinsic / cell_w.max(1.0)).ceil().max(1.0)
            * line_height(&cs);
        let declared_h = declared_len(dom, sheets, placement.node, "height", cs.font_size)
            .or(cs.height);
        let need = declared_h.unwrap_or(content_h + chrome)
            .max(estimated + chrome).max(line_height(&cs) + chrome);
        passes.push(CellPass {
            placement: pi, idx,
            boxes: box_start..l.boxes.len(), runs: run_start..l.runs.len(),
            shapes: shape_start..l.svg_shapes.len(), texts: text_start..l.svg_texts.len(),
            content_h, chrome, need,
            valign: declared_string(dom, sheets, placement.node, "vertical-align")
                .unwrap_or_default(),
        });
    }

    // A row-spanning cell distributes its height across the rows it covers.
    let mut row_heights = vec![0.0f32; rows.len().max(1)];
    for pass in &passes {
        let placement = &placements[pass.placement];
        let per = pass.need / placement.row_span as f32;
        for r in placement.row..placement.row + placement.row_span {
            if r < row_heights.len() { row_heights[r] = row_heights[r].max(per); }
        }
    }
    let mut row_y = Vec::with_capacity(row_heights.len() + 1);
    let mut cursor_y = table_y;
    for h in &row_heights {
        row_y.push(cursor_y);
        cursor_y += *h + spacing;
    }
    row_y.push(cursor_y);

    for pass in &passes {
        let placement = &placements[pass.placement];
        let target_y = row_y[placement.row];
        let cell_h = row_y[(placement.row + placement.row_span).min(row_heights.len())]
            - target_y - spacing;
        let dy = target_y - table_y;
        l.boxes[pass.idx].y = target_y;
        l.boxes[pass.idx].height = cell_h.max(1.0);
        for b in l.boxes[pass.boxes.start + 1..pass.boxes.end].iter_mut() { b.y += dy; }
        for r in l.runs[pass.runs.clone()].iter_mut() { r.y += dy; }
        for s in l.svg_shapes[pass.shapes.clone()].iter_mut() { s.y += dy; }
        for t in l.svg_texts[pass.texts.clone()].iter_mut() { t.y += dy; }
        let free = (cell_h - pass.chrome - pass.content_h).max(0.0);
        let factor = match pass.valign.as_str() {
            "top" => 0.0,
            "bottom" => 1.0,
            _ => 0.5,
        };
        let offset = free * factor;
        if offset > 0.0 {
            for b in l.boxes[pass.boxes.start + 1..pass.boxes.end].iter_mut() { b.y += offset; }
            for r in l.runs[pass.runs.clone()].iter_mut() { r.y += offset; }
            for s in l.svg_shapes[pass.shapes.clone()].iter_mut() { s.y += offset; }
            for t in l.svg_texts[pass.texts.clone()].iter_mut() { t.y += offset; }
        }
    }

    if collapsed {
        let mut line = ComputedStyle::default();
        line.display = Display::None;
        line.background = border_color;
        for (ri, h) in row_heights.iter().enumerate() {
            l.push_box(Box {
                node: None, x, y: row_y[ri] + h, width: table_w, height: 1.0,
                style: line.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
        }
        for ci in 1..col_count {
            let vx = x + desired.iter().take(ci).fold(0.0, |a, v| a + v) + spacing * ci as f32;
            l.push_box(Box {
                node: None, x: vx, y: table_y, width: 1.0, height: cursor_y - table_y,
                style: line.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
        }
    }
    let mut caption_extra = 0.0f32;
    if caption_side == "bottom" {
        emit_captions(l, cursor_y);
        for (_, _, cs, _) in &captions { caption_extra += line_height(cs) + 4.0; }
    }
    cursor_y - table_y + caption_extra - spacing
}

fn is_control(tag: Option<&str>) -> bool {
    matches!(tag, Some("input" | "button" | "textarea" | "select"))
}

fn collect_options(dom: &Dom, node: NodeId, out: &mut Vec<NodeId>) {
    for child in dom.children(node) {
        match dom.tag(child) {
            Some("option") => out.push(child),
            Some("optgroup") => collect_options(dom, child, out),
            _ => {}
        }
    }
}

fn control_text(dom: &Dom, sheets: &[Stylesheet], node: NodeId) -> (String, bool) {
    let tag = dom.tag(node);
    if tag == Some("textarea") {
        return (transform_text(dom, sheets, node, dom.text_content(node).trim().to_string()), false);
    }
    if tag == Some("select") {
        let mut options = Vec::new();
        collect_options(dom, node, &mut options);
        let mut chosen = None;
        let first = options.first().map(|o| dom.text_content(*o).trim().to_string());
        for option in options {
            if dom.attr(option, "selected").is_some() {
                chosen = Some(dom.text_content(option).trim().to_string());
                break;
            }
        }
        return (transform_text(dom, sheets, node, chosen.or(first).unwrap_or_default()), false);
    }
    if tag == Some("button") {
        return (transform_text(dom, sheets, node, collapse_ws(&dom.text_content(node))), false);
    }
    if tag == Some("input")
        && dom.attr(node, "type").unwrap_or("text").eq_ignore_ascii_case("date")
        && dom.attr(node, "value").unwrap_or("").is_empty() {
        return ("гггг-мм-дд".into(), true);
    }
    if let Some(value) = dom.attr(node, "value") {
        if !value.is_empty() {
            let kind = dom.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
            let displayed = if kind == "password" { "•".repeat(value.chars().count()) } else { value.to_string() };
            return (transform_text(dom, sheets, node, displayed), false);
        }
    }
    if let Some(placeholder) = dom.attr(node, "placeholder") {
        if !placeholder.is_empty() { return (transform_text(dom, sheets, node, placeholder.to_string()), true); }
    }
    (String::new(), false)
}

fn control_size(dom: &Dom, sheets: &[Stylesheet], node: NodeId, style: &ComputedStyle, available: f32) -> (f32, f32) {
    let tag = dom.tag(node);
    let kind = dom.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
    if tag == Some("input") && (kind == "checkbox" || kind == "radio") {
        return (16.0, 16.0);
    }
    if tag == Some("input") {
        match kind.as_str() {
            "range" => return (160.0, 24.0),
            "color" => return (36.0, 28.0),
            "date" => return (140.0, 28.0),
            "number" => return (120.0, 28.0),
            _ => {}
        }
    }
    let (text, _) = control_text(dom, sheets, node);
    let fs = style.font_size.max(1.0);
    let lh = line_height(style);
    let pad_h = if style.padding.horizontal() > 0.0 { style.padding.horizontal() } else { 14.0 };
    let pad_v = if style.padding.vertical() > 0.0 { style.padding.vertical() } else { 8.0 };
    let border = if style.border_width.horizontal() > 0.0 { style.border_width.horizontal() } else { 2.0 };
    let declared_w = declared_len(dom, sheets, node, "width", fs).or(style.width);
    let css_pct = declared_string(dom, sheets, node, "width")
        .and_then(|v| v.strip_suffix('%')?.parse::<f32>().ok())
        .map(|n| n.clamp(0.0, 100.0) / 100.0 * available);
    let intrinsic = match tag {
        Some("textarea") => dom.attr(node, "cols")
            .and_then(|v| v.parse::<f32>().ok())
            .map(|n| (n * fs * 0.62 + pad_h + border).max(1.0))
            .unwrap_or(220.0),
        Some("select") => (measure_styled(&text, fs, style.font_weight >= 600) + pad_h + border + 18.0).min(220.0),
        Some("button") => measure_styled(&text, fs, style.font_weight >= 600) + pad_h + border,
        _ => dom.attr(node, "size").and_then(|v| v.parse::<f32>().ok())
            .map(|n| n * fs * 0.62 + pad_h + border)
            .unwrap_or(160.0),
    };
    let w = css_pct.or(declared_w)
        .map(|v| if matches!(tag, Some("button" | "select" | "input")) { v.max(intrinsic) } else { v })
        .unwrap_or(intrinsic);
    let declared_h = declared_len(dom, sheets, node, "height", fs).or(style.height);
    let h = declared_h.unwrap_or_else(|| if tag == Some("textarea") {
        dom.attr(node, "rows")
            .and_then(|v| v.parse::<f32>().ok())
            .map(|n| n * lh + pad_v + border)
            .unwrap_or(88.0)
    } else { lh + pad_v + border });
    (w.max(1.0).min(available.max(1.0)), h.max(1.0))
}

/// Push a control box plus its value/placeholder text. Returns the box index
/// and the range of runs created, so inline placement can shift them together.
fn iframe_size(dom: &Dom, node: NodeId) -> (f32, f32) {
    let w: f32 = dom.attr(node, "width").and_then(|v| v.parse().ok()).unwrap_or(300.0);
    let h: f32 = dom.attr(node, "height").and_then(|v| v.parse().ok()).unwrap_or(150.0);
    (w.max(1.0), h.max(1.0))
}

fn make_iframe_box(
    l: &mut Layout, dom: &Dom, node: NodeId, style: &ComputedStyle, x: f32, y: f32, w: f32, h: f32,
) -> usize {
    let mut cs = style.clone();
    if (cs.background >> 24) == 0 { cs.background = 0xfff8_f8f8; }
    if cs.border_width.top <= 0.0 {
        cs.border_width = Edge { top: 2.0, right: 2.0, bottom: 2.0, left: 2.0 };
    }
    if cs.border_color == 0 { cs.border_color = 0xff99_99aa; }
    let idx = l.push_box(Box {
        node: Some(node), x, y, width: w, height: h,
        style: cs, children: Vec::new(), runs: Vec::new(), z_index: 0,
    });
    let text = "iframe";
    let fs = 14.0;
    let tw = measure_styled(text, fs, false);
    let ri = l.runs.len();
    l.runs.push(Run {
        text: text.into(), x: x + (w - tw).max(0.0) * 0.5, y: y + (h - fs).max(0.0) * 0.5,
        width: tw, height: fs,
        style: ComputedStyle { color: 0xff88_8899, font_size: fs, ..ComputedStyle::default() },
        node,
    });
    l.boxes[idx].runs.push(ri);
    let _ = dom;
    idx
}

fn push_decor(l: &mut Layout, bx: f32, by: f32, bw: f32, bh: f32, color: u32) {
    let mut ds = ComputedStyle::default();
    ds.display = Display::None;
    ds.background = color;
    l.push_box(Box {
        node: None, x: bx, y: by, width: bw, height: bh,
        style: ds, children: Vec::new(), runs: Vec::new(), z_index: 0,
    });
}

fn make_control_box(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId, style: &ComputedStyle,
    x: f32, y: f32, w: f32, h: f32,
) -> (usize, Range<usize>) {
    let run_start = l.runs.len();
    let tag = dom.tag(node);
    let kind = dom.attr(node, "type").unwrap_or("text").to_ascii_lowercase();
    let checkbox = tag == Some("input") && (kind == "checkbox" || kind == "radio");
    let mut cs = style.clone();
    if (cs.background >> 24) == 0 {
        cs.background = if tag == Some("button") { 0xffe8_e8e8 } else { 0xffff_ffff };
    }
    if cs.border_width.top <= 0.0 {
        cs.border_width = Edge { top: 1.0, right: 1.0, bottom: 1.0, left: 1.0 };
    }
    if cs.border_radius <= 0.0 { cs.border_radius = if checkbox { 2.0 } else { 4.0 }; }
    if cs.padding.horizontal() <= 0.0 { cs.padding.left = 6.0; cs.padding.right = 6.0; }
    if cs.padding.vertical() <= 0.0 { cs.padding.top = 4.0; cs.padding.bottom = 4.0; }
    let idx = l.push_box(Box {
        node: Some(node), x, y, width: w, height: h,
        style: cs.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
    });

    if checkbox {
        if dom.attr(node, "checked").is_some() {
            let mark = if kind == "radio" { "•" } else { "✓" };
            let fs = cs.font_size.min(13.0);
            let tw = measure_styled(mark, fs, true);
            let run_idx = l.runs.len();
            l.runs.push(Run {
                text: mark.into(), x: x + (w - tw) * 0.5, y: y + (h - fs) * 0.5,
                width: tw, height: fs, style: ComputedStyle {
                    color: 0xff1a5fb4, font_size: fs, font_weight: 700, ..cs.clone()
                }, node,
            });
            l.boxes[idx].runs.push(run_idx);
        }
        return (idx, run_start..l.runs.len());
    }

    if tag == Some("input") && kind == "range" {
        push_decor(l, x + 8.0, y + h * 0.5 - 2.0, w - 16.0, 4.0, 0xffbbbbbb);
        let value = dom.attr(node, "value").and_then(|v| v.parse::<f32>().ok()).unwrap_or(50.0);
        let min = dom.attr(node, "min").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        let max = dom.attr(node, "max").and_then(|v| v.parse::<f32>().ok()).unwrap_or(100.0);
        let fraction = ((value - min) / (max - min).max(0.001)).clamp(0.0, 1.0);
        push_decor(l, x + 8.0 + (w - 28.0) * fraction, y + h * 0.5 - 6.0, 12.0, 12.0, 0xff2a5fcc);
        return (idx, run_start..l.runs.len());
    }
    if tag == Some("input") && kind == "color" {
        let color = dom.attr(node, "value").and_then(parse_css_color).unwrap_or(0xff0000ff);
        push_decor(l, x + 4.0, y + 4.0, w - 8.0, h - 8.0, color);
        return (idx, run_start..l.runs.len());
    }

    let (text, placeholder) = control_text(dom, sheets, node);
    if text.is_empty() { return (idx, run_start..l.runs.len()); }
    let fs = cs.font_size.max(1.0);
    let lh = line_height(&cs);
    let x0 = x + cs.padding.left + cs.border_width.left;
    let y0 = y + cs.padding.top + cs.border_width.top;
    for (line_no, line) in text.split('\n').enumerate() {
        let tw = measure_styled(line, fs, cs.font_weight >= 600);
        let rx = if tag == Some("button") {
            x0 + (w - cs.padding.horizontal() - cs.border_width.horizontal() - tw).max(0.0) * 0.5
        } else { x0 };
        let ry = y0 + line_no as f32 * lh + (lh - fs) * 0.75;
        let mut rs = cs.clone();
        if placeholder { rs.color = 0xff9a9a9a; }
        let run_idx = l.runs.len();
        l.runs.push(Run { text: line.to_string(), x: rx, y: ry, width: tw, height: lh, style: rs, node });
        l.boxes[idx].runs.push(run_idx);
    }
    if tag == Some("input") && kind == "date" {
        push_decor(l, x + w - 20.0, y + 7.0, 11.0, 11.0, 0xff667788);
    }
    if tag == Some("input") && kind == "number" {
        push_decor(l, x + w - 16.0, y + 5.0, 9.0, 5.0, 0xff556677);
        push_decor(l, x + w - 16.0, y + h - 10.0, 9.0, 5.0, 0xff556677);
    }
    (idx, run_start..l.runs.len())
}

fn line_height(style: &ComputedStyle) -> f32 {
    let fs = style.font_size.max(1.0);
    let declared = if style.line_height > 0.0 && style.line_height <= 4.0 {
        style.line_height * fs
    } else {
        style.line_height.max(fs * 1.2)
    };
    declared.max(ferrum_render::font_line_height(fs)).max(fs * 1.1)
}

fn media_matches(condition: &str, width: f32) -> bool {
    let condition = condition.to_ascii_lowercase();
    for part in condition.split("and") {
        let part = part.trim().trim_matches(|c| c == '(' || c == ')');
        if let Some(value) = part.strip_prefix("max-width") {
            let value = value.trim().trim_start_matches(':').trim();
            if let Some(px) = value.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()) {
                if width > px { return false; }
            }
        }
        if let Some(value) = part.strip_prefix("min-width") {
            let value = value.trim().trim_start_matches(':').trim();
            if let Some(px) = value.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()) {
                if width < px { return false; }
            }
        }
    }
    true
}

fn needs_counters(sheets: &[Stylesheet]) -> bool {
    sheets.iter().any(|sheet| sheet.rules.iter().any(|rule| {
        rule.declarations.iter().any(|(k, v)| {
            matches!(k.as_str(), "counter-reset" | "counter-increment")
                || (k == "content" && v.contains("counter"))
        })
    }))
}

/// Full layout with the historical semantics: no culling, no depth ceiling.
pub fn layout(dom: &Dom, sheets: &[Stylesheet], viewport_width: f32) -> Layout {
    DECL_CACHE.with(|c| c.borrow_mut().clear());
    STYLE_CACHE.with(|c| c.borrow_mut().clear());
    MATCH_CACHE.with(|c| c.borrow_mut().clear());
    CSS_VAR_CACHE.with(|c| c.borrow_mut().clear());
    RULE_INDEX.with(|c| c.borrow_mut().clear());
    MATCH_RESULT_CACHE.with(|c| c.borrow_mut().clear());
    WIDTH_CACHE.with(|c| c.borrow_mut().clear());
    let options = LayoutOptions {
        viewport_width,
        culling: false,
        max_depth: usize::MAX,
        ..LayoutOptions::default()
    };
    layout_with(dom, sheets, options)
}

/// Viewport-aware layout. Persistent style/declaration/shaping caches are
/// reused; call [`invalidate`] after mutating a subtree so only dirty nodes
/// are recomputed, and offscreen subtrees never produce boxes or runs.
pub fn layout_viewport(dom: &Dom, sheets: &[Stylesheet], options: LayoutOptions) -> Layout {
    layout_with(dom, sheets, options)
}

fn rss_hwm_kb() -> usize {
    std::fs::read_to_string("/proc/self/status").ok().and_then(|s|
        s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l|
            l.split_whitespace().nth(1).and_then(|v| v.parse::<usize>().ok()))).unwrap_or(0)
}

fn layout_with(dom: &Dom, sheets: &[Stylesheet], options: LayoutOptions) -> Layout {
    let viewport_width = options.viewport_width;
    let mem_prof = std::env::var_os("FERRUM_LAYOUT_MEM").is_some();
    if mem_prof { eprintln!("LAYOUT-MEM-ENTER hwm={}kb nodes={}", rss_hwm_kb(), dom.nodes.len()); }
    let prof = std::env::var_os("FERRUM_LAYOUT_PROF").is_some();
    let mark = |label: &str, t: std::time::Instant| {
        if prof { eprintln!("LAYOUT-PROF {label} {:?}", t.elapsed()); }
    };
    let mut t = std::time::Instant::now();
    set_ctx_options(options);
    ACTIVE_CONTAINER_WIDTH.set(viewport_width);
    let sheets: Vec<Stylesheet> = sheets.iter().map(|sheet| Stylesheet {
        rules: sheet.rules.iter()
            .filter(|rule| rule.media.as_deref()
                .map_or(true, |condition| media_matches(condition, viewport_width)))
            .cloned()
            .collect(),
        keyframes: sheet.keyframes.clone(),
        layer_order: sheet.layer_order.clone(),
        properties: sheet.properties.clone(),
    }).collect();
    let mut l = Layout {
        boxes: Vec::new(), runs: Vec::new(), width: viewport_width,
        height: 0.0, background_images: Vec::new(), image_hints: Vec::new(),
        gradients: Vec::new(), svg_shapes: Vec::new(), svg_texts: Vec::new(),
        transforms: Vec::new(),
        filters: Vec::new(), sticky: Vec::new(),
        clips: Vec::new(), masks: Vec::new(), blends: Vec::new(),
        scrolls: Vec::new(), svg_paints: Vec::new(), foreign_objects: Vec::new(),
        image_sources: Vec::new(),
        view_transitions: Vec::new(), anchors: Vec::new(), animations: Vec::new(),
        animation_states: Vec::new(), scroll_snaps: Vec::new(),
        writing_modes: Vec::new(), svg_images: Vec::new(), svg_uses: Vec::new(),
        svg_gradients: Vec::new(), svg_fill_links: Vec::new(),
        counter_values: HashMap::new(),
        fragments: Vec::new(), ruby: Vec::new(), math: Vec::new(),
    };
    let root = dom.document_element().unwrap_or(dom.root);
    if options.culling {
        let primed = LAYOUT_CTX.with(|c| {
            let ctx = c.borrow();
            ctx.active_dom == dom_key(dom)
                && root.as_usize() < ctx.heights.len()
                && ctx.heights[root.as_usize()].is_finite()
        });
        if !primed { prime_height_hints(dom, root); }
    }
    if !sheets.is_empty() { prime_dom_facts(dom, root); }
    mark("prime", t); t = std::time::Instant::now();
    let __tc = std::time::Instant::now();
    if needs_counters(&sheets) {
        let counter_rules: Vec<(usize, usize)> = sheets.iter().enumerate()
            .flat_map(|(si, sheet)| sheet.rules.iter().enumerate()
                .filter(|(_, r)| r.declarations.iter().any(|(k, _)| {
                    matches!(k.as_str(), "counter-reset" | "counter-increment")
                }))
                .map(move |(ri, _)| (si, ri)))
            .collect();
        let content_rules: Vec<(usize, usize)> = sheets.iter().enumerate()
            .flat_map(|(si, sheet)| sheet.rules.iter().enumerate()
                .filter(|(_, r)| r.declarations.iter().any(|(k, v)| {
                    k == "content" && v.contains("counter")
                }))
                .map(move |(ri, _)| (si, ri)))
            .collect();
        if prof { eprintln!("LAYOUT-PROF counter-rules {} content-rules {}", counter_rules.len(), content_rules.len()); }
        let mut counters = HashMap::new();
        collect_counter_values(dom, &sheets, root, &counter_rules, &content_rules,
            &mut counters, &mut l.counter_values);
    }
    if prof { eprintln!("LAYOUT-PROF counters {:?}", __tc.elapsed()); }
    let __ts = std::time::Instant::now();
    let style = compute_root_style(dom, &sheets, root);
    let idx = l.push_box(Box { node: Some(root), x: 0.0, y: 0.0, width: viewport_width, height: 0.0, style, children: Vec::new(), runs: Vec::new(), z_index: 0 });
    let avail = viewport_width - l.boxes[idx].style.margin.horizontal() - l.boxes[idx].style.padding.horizontal();
    if prof { eprintln!("LAYOUT-PROF setup {:?}", __ts.elapsed()); }
    let (children_h, _) = layout_children(&mut l, dom, &sheets, root, 8.0, 8.0, avail, idx, None, 0);
    mark("children", t); t = std::time::Instant::now();
    let root_box_h = children_h + l.boxes[idx].style.padding.vertical() + l.boxes[idx].style.border_width.vertical();
    l.boxes[idx].height = root_box_h;
    l.height = root_box_h + 16.0;
    l.animation_states = l.animations.iter().map(|a| AnimationState {
        node: a.node, name: a.name.clone(), duration: a.duration,
        elapsed: 0.0, easing: a.easing.clone(),
        start: a.start.clone(), end: a.end.clone(),
    }).collect();
    apply_anchors(&mut l, dom, &sheets);
    apply_transforms(&mut l, dom, &sheets);
    apply_clipping(&mut l, dom, &sheets);
    mark("post", t);
    if let Some(page_h) = options.fragment_height.filter(|h| *h > 0.0) {
        for (i, b) in l.boxes.iter().enumerate() {
            let Some(node) = b.node else { continue };
            let before = declared_string(dom, &sheets, node, "break-before")
                .or_else(|| declared_string(dom, &sheets, node, "page-break-before"))
                .unwrap_or_default();
            let inside = declared_string(dom, &sheets, node, "break-inside")
                .or_else(|| declared_string(dom, &sheets, node, "page-break-inside"))
                .unwrap_or_default();
            let crosses = b.y.div_euclid(page_h) != (b.y + b.height).div_euclid(page_h);
            if crosses || before == "always" || before == "page"
                || inside == "avoid" && crosses {
                l.fragments.push(FragmentRequest {
                    node, page: (b.y / page_h) as usize, y: b.y,
                    kind: (if before == "always" || before == "page" { "before" }
                           else if inside == "avoid" { "avoid" } else { "split" }).to_string(),
                });
            }
            let _ = i;
        }
    }
    l.boxes.sort_by_key(|b| b.z_index);
    if std::env::var_os("FERRUM_LAYOUT_MEM").is_some() {
        let rss = rss_hwm_kb();
        eprintln!("LAYOUT-MEM hwm={}kb boxes={} runs={} styles={} decls={} matches={} rule_results={} rules_index={} heights={} facts={} counters={}",
            rss, l.boxes.len(), l.runs.len(),
            STYLE_CACHE.with(|c| c.borrow().len()), DECL_CACHE.with(|c| c.borrow().len()),
            MATCH_CACHE.with(|c| c.borrow().len()), MATCH_RESULT_CACHE.with(|c| c.borrow().len()),
            RULE_INDEX.with(|c| c.borrow().len()),
            LAYOUT_CTX.with(|c| c.borrow().heights.len()),
            LAYOUT_CTX.with(|c| c.borrow().classes.len() + c.borrow().tags.len() + c.borrow().ids.len()),
            l.counter_values.len());
    }
    l
}

/// Incremental layout front-end. Persists height/shape/style caches between
/// passes; `invalidate` scopes recomputation to a mutated subtree.
pub struct LayoutEngine {
    options: LayoutOptions,
    relayouts: usize,
}

impl LayoutEngine {
    pub fn new(viewport_width: f32, viewport_height: f32) -> Self {
        let mut options = LayoutOptions::default();
        options.viewport_width = viewport_width;
        options.viewport_height = viewport_height;
        Self { options, relayouts: 0 }
    }

    pub fn options(&self) -> &LayoutOptions { &self.options }
    pub fn options_mut(&mut self) -> &mut LayoutOptions { &mut self.options }

    pub fn invalidate(&mut self, dom: &Dom, node: NodeId) { invalidate(dom, node); }

    pub fn scroll_to(&mut self, y: f32) { self.options.scroll_y = y.max(0.0); }

    pub fn relayout(&mut self, dom: &Dom, sheets: &[Stylesheet]) -> Layout {
        self.relayouts += 1;
        layout_viewport(dom, sheets, self.options)
    }

    /// Number of relayouts and the count of cached subtree heights.
    pub fn stats(&self) -> (usize, usize) {
        let hints = LAYOUT_CTX.with(|c| c.borrow().heights.len());
        (self.relayouts, hints)
    }
}

impl Layout {
    fn push_box(&mut self, b: Box) -> usize {
        let i = self.boxes.len();
        self.boxes.push(b);
        i
    }
}

/// A token in the inline flow. Text, explicit line breaks and atomic boxes
/// (images / inline-block elements) all participate in the same wrapping pass.
#[derive(Clone, Debug)]
enum InlineItem {
    Text { node: NodeId, text: String, style: ComputedStyle },
    Break,
    Block {
        box_idx: usize,
        style: ComputedStyle,
        width: f32,
        height: f32,
        x: f32,
        y: f32,
        off_y: f32,
        boxes: Range<usize>,
        runs: Range<usize>,
        shapes: Range<usize>,
        texts: Range<usize>,
    },
}

#[derive(Clone, Debug)]
struct LineItem {
    item_idx: usize,
    text: Option<String>,
    range: Option<(usize, usize)>,
    x_offset: f32,
    advance: f32,
}

#[derive(Clone, Debug)]
struct Line {
    items: Vec<LineItem>,
    width: f32,
    height: f32,
}

struct FlexItem {
    idx: usize,
    w: f32,
    h: f32,
    boxes: Range<usize>,
    runs: Range<usize>,
    grow: f32,
    area: Option<(usize, usize, usize, usize)>,
}

fn layout_flex_children(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], parent: NodeId,
    start_x: f32, start_y: f32, available: f32, parent_idx: usize, depth: usize,
) -> (f32, f32) {
    let pstyle = l.boxes[parent_idx].style.clone();
    let inner_y = start_y + pstyle.padding.top + pstyle.border_width.top;
    let x = start_x + pstyle.padding.left + pstyle.border_width.left;
    let content_width = (available - pstyle.padding.horizontal() - pstyle.border_width.horizontal()).max(1.0);
    let column = pstyle.flex_direction.trim().eq_ignore_ascii_case("column");
    let gap = declared_len(dom, sheets, parent, "gap", pstyle.font_size)
        .or_else(|| declared_len(dom, sheets, parent, "column-gap", pstyle.font_size))
        .unwrap_or(0.0)
        .max(0.0);
    let justify = pstyle.justify_content.trim().to_ascii_lowercase();
    let align = declared_string(dom, sheets, parent, "align-items")
        .unwrap_or_else(|| "stretch".into());

    let mut items: Vec<FlexItem> = Vec::new();
    for child in dom.children(parent) {
        let box_start = l.boxes.len();
        let run_start = l.runs.len();
        match &dom.nodes[child].kind {
            ferrum_html::NodeKind::Text(text) => {
                let text = style_text(dom, sheets, parent, &pstyle, collapse_ws(text.as_str()));
                if text.is_empty() { continue; }
                let w = measure_styled(&text, pstyle.font_size, pstyle.font_weight >= 600);
                let lh = line_height(&pstyle);
                let idx = l.push_box(Box {
                    node: None, x: 0.0, y: 0.0, width: w, height: lh,
                    style: pstyle.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                });
                let ri = l.runs.len();
                l.runs.push(Run {
                    text: text.clone(), x: 0.0, y: (lh - pstyle.font_size) * 0.75,
                    width: w, height: lh, style: pstyle.clone(), node: child,
                });
                l.boxes[idx].runs.push(ri);
                items.push(FlexItem {
                    idx, w, h: lh, boxes: (box_start + 1)..l.boxes.len(),
                    runs: run_start..l.runs.len(), grow: 0.0, area: None,
                });
            }
            ferrum_html::NodeKind::Element { tag, .. } => {
                let style = child_style(dom, sheets, child, &pstyle);
                if style.display == Display::None { continue; }
                let tag = tag.as_str();
                let declared_w = declared_len(dom, sheets, child, "width", style.font_size).or(style.width);
                let grow = declared_len(dom, sheets, child, "flex-grow", style.font_size).unwrap_or(0.0);
                let (w, h, idx) = if is_control(Some(&tag)) {
                    let (w, h) = control_size(dom, sheets, child, &style, content_width);
                    let (idx, _) = make_control_box(l, dom, sheets, child, &style, 0.0, 0.0, w, h);
                    (w, h, idx)
                } else {
                    let w = declared_w.unwrap_or(if column { content_width }
                        else {
                            measure_styled(&collapse_ws(&dom.text_content(child)),
                                style.font_size, style.font_weight >= 600)
                                + style.padding.horizontal() + style.border_width.horizontal()
                        }).max(1.0);
                    let idx = l.push_box(Box {
                        node: Some(child), x: 0.0, y: 0.0, width: w, height: 0.0,
                        style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                    let (content_h, _) = layout_children(l, dom, sheets, child, 0.0, 0.0, w, idx, None, depth + 1);
                    let declared_h = declared_len(dom, sheets, child, "height", style.font_size).or(style.height);
                    let h = declared_h.unwrap_or(content_h + style.padding.vertical() + style.border_width.vertical())
                        .max(1.0);
                    l.boxes[idx].height = h;
                    (w, h, idx)
                };
                items.push(FlexItem {
                    idx, w, h, boxes: (box_start + 1)..l.boxes.len(),
                    runs: run_start..l.runs.len(), grow, area: None,
                });
            }
            _ => {}
        }
    }

    let n = items.len();
    if n == 0 { return (0.0, x); }
    let wrap = declared_string(dom, sheets, parent, "flex-wrap")
        .map_or(false, |v| v.contains("wrap"));
    let row_gap = declared_len(dom, sheets, parent, "row-gap", pstyle.font_size)
        .unwrap_or(gap).max(0.0);
    let parent_height = l.boxes[parent_idx].style.height
        .or_else(|| declared_len(dom, sheets, parent, "height", pstyle.font_size));
    let container_cross = if column { content_width } else {
        parent_height.unwrap_or_else(|| items.iter().map(|i| i.h).fold(0.0, f32::max))
    };

    let mut lines: Vec<(Vec<usize>, f32)> = Vec::new();
    if !column && wrap {
        let mut current = Vec::new();
        let mut used = 0.0f32;
        for (i, item) in items.iter().enumerate() {
            let add = item.w + if current.is_empty() { 0.0 } else { gap };
            if !current.is_empty() && used + add > content_width {
                lines.push((std::mem::take(&mut current), used));
                used = 0.0;
            }
            used += item.w + if current.is_empty() { 0.0 } else { gap };
            current.push(i);
        }
        if !current.is_empty() { lines.push((current, used)); }
    } else {
        let total: f32 = items.iter()
            .fold(0.0, |acc, i| acc + if column { i.h } else { i.w });
        lines.push(((0..n).collect(), total + gap * (n - 1) as f32));
    }

    let line_heights: Vec<f32> = lines.iter().map(|(ids, _)| {
        ids.iter().map(|i| items[*i].h).fold(0.0, f32::max)
    }).collect();
    let total_cross: f32 = line_heights.iter().fold(0.0, |a, h| a + h)
        + row_gap * (lines.len() - 1) as f32;
    let align_content = declared_string(dom, sheets, parent, "align-content").unwrap_or_default();
    let (line_lead, line_between) = if lines.len() > 1 {
        let extra = (parent_height.unwrap_or(total_cross) - total_cross).max(0.0);
        match align_content.as_str() {
            "center" => (extra * 0.5, row_gap),
            "space-between" => (0.0, row_gap + if lines.len() > 1 { extra / (lines.len() - 1) as f32 } else { 0.0 }),
            "space-around" => (extra / (2.0 * lines.len() as f32),
                row_gap + extra / lines.len() as f32),
            _ => (0.0, row_gap),
        }
    } else { (0.0, row_gap) };

    let mut line_y = inner_y + line_lead;
    let mut last_cursor = inner_y;
    let mut last_between = 0.0f32;
    for (line_index, (ids, line_used)) in lines.iter().enumerate() {
        let line_free = (content_width - line_used).max(0.0);
        let line_grow: f32 = ids.iter().map(|i| items[*i].grow).sum();
        let (lead, between) = if line_grow > 0.0 {
            (0.0, gap)
        } else {
            match justify.as_str() {
                "center" => (line_free * 0.5, gap),
                "flex-end" | "end" | "right" => (line_free, gap),
                "space-between" => (0.0, gap + if ids.len() > 1 { line_free / (ids.len() - 1) as f32 } else { 0.0 }),
                "space-around" => (line_free / (2.0 * ids.len() as f32), gap + line_free / ids.len() as f32),
                _ => (0.0, gap),
            }
        };
        let mut cursor = (if column { inner_y } else { x }) + lead;
        for &li in ids {
            let item = &items[li];
            let extra = if line_grow > 0.0 { line_free * item.grow / line_grow } else { 0.0 };
            let item_main = (if column { item.h } else { item.w }) + extra;
            let item_cross = if column { item.w } else { item.h };
            let cross_base = if lines.len() > 1 { line_heights[line_index] } else { container_cross };
            let cross_offset = if align == "center" {
                (cross_base - item_cross) * 0.5
            } else { 0.0 };
            let stretch = align != "center" && align != "flex-start" && align != "start";
            let bx = if column { x + cross_offset.max(0.0) } else { cursor };
            let by = if column { cursor } else { line_y + cross_offset.max(0.0) };
            l.boxes[item.idx].x = bx;
            l.boxes[item.idx].y = by;
            if column {
                if stretch { l.boxes[item.idx].width = content_width; }
                l.boxes[item.idx].height = item_main;
            } else {
                l.boxes[item.idx].width = item_main;
                if stretch { l.boxes[item.idx].height = line_heights[line_index]; }
            }
            for j in item.boxes.clone() { l.boxes[j].x += bx; l.boxes[j].y += by; }
            for j in item.runs.clone() { l.runs[j].x += bx; l.runs[j].y += by; }
            cursor += item_main + between;
            last_cursor = cursor;
            last_between = between;
        }
        line_y += line_heights[line_index] + line_between;
    }

    let consumed = if column { last_cursor - inner_y - last_between } else {
        if lines.len() > 1 { line_y - line_between - inner_y } else { container_cross }
    };
    (consumed, x)
}

/// A float already placed in the current formatting context. `edge` is its
/// inner edge in content coordinates (right edge for left floats, left edge
/// for right floats), so wrapping text can be kept clear of it.
#[derive(Clone, Copy, Debug)]
struct FloatRect {
    left: bool,
    edge: f32,
    top: f32,
    bottom: f32,
}

fn active_float_insets(floats: &[FloatRect], y: f32, x: f32, content_width: f32) -> (f32, f32) {
    let mut left = 0.0f32;
    let mut right = 0.0f32;
    for f in floats {
        if f.bottom <= y + 0.5 || f.top > y + 0.5 { continue; }
        if f.left {
            left = left.max(f.edge - x);
        } else {
            right = right.max(x + content_width - f.edge);
        }
    }
    (left.max(0.0), right.max(0.0))
}

/// Baseline of the text in a line box: the top-left of a run plus the font
/// ascent. Inline boxes with `vertical-align:baseline` are placed against it.
fn line_text_baseline(y: f32, style: &ComputedStyle, line_h: f32) -> f32 {
    let th = line_height(style);
    y + (line_h - th) * 0.5 + (th - style.font_size) * 0.75
        + ferrum_render::font_ascent(style.font_size)
}

fn positioned_ancestor_rect(
    l: &Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId, fallback: (f32, f32, f32, f32),
) -> (f32, f32, f32, f32) {
    let mut current = node;
    while let Some(parent) = dom.nodes[current].parent {
        if let Some(box_) = l.boxes.iter().find(|b| b.node == Some(parent)) {
            let pos = declared_string(dom, sheets, parent, "position").unwrap_or_default();
            if matches!(pos.as_str(), "relative" | "absolute" | "fixed" | "sticky") {
                let x = box_.x + box_.style.border_width.left;
                let y = box_.y + box_.style.border_width.top;
                let w = box_.width - box_.style.border_width.horizontal();
                let h = box_.height - box_.style.border_width.vertical();
                return (x, y, w.max(0.0), h.max(0.0));
            }
        }
        current = parent;
    }
    fallback
}

fn grid_columns(value: &str, content_width: f32, gap: f32) -> Vec<f32> {
    let value = value.trim();
    if let Some(inner) = value.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
        let mut parts = inner.split(',').map(str::trim);
        if let (Some(count), Some(size)) = (parts.next(), parts.next()) {
            if let Ok(n) = count.parse::<usize>() {
                if n > 0 && n <= 32 {
                    let fixed = size.strip_suffix("px").and_then(|v| v.parse::<f32>().ok());
                    return if let Some(px) = fixed {
                        vec![px; n]
                    } else {
                        vec![((content_width - gap * (n - 1) as f32) / n as f32).max(1.0); n]
                    };
                }
            }
        }
    }
    let mut cols = Vec::new();
    for token in value.split_whitespace() {
        if let Some(px) = token.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()) {
            cols.push(px);
        } else if token.ends_with("fr") {
            cols.push(content_width / 3.0);
        }
    }
    if cols.is_empty() { vec![content_width] } else { cols }
}

fn parse_grid_areas(value: &str) -> HashMap<String, (usize, usize, usize, usize)> {
    let mut rows: Vec<Vec<&str>> = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find(|c| c == '"' || c == '\'') {
        let quote = rest.as_bytes()[start] as char;
        rest = &rest[start + 1..];
        let Some(end) = rest.find(quote) else { break; };
        rows.push(rest[..end].split_whitespace().collect());
        rest = &rest[end + 1..];
    }
    let mut out = HashMap::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, name) in row.iter().enumerate() {
            if name == &"." || out.contains_key(*name) { continue; }
            let mut cspan = 1;
            while row.get(c + cspan).copied() == Some(*name) { cspan += 1; }
            let mut rspan = 1;
            while rows.get(r + rspan).and_then(|next| next.get(c)).copied() == Some(*name) { rspan += 1; }
            out.insert((*name).to_string(), (r, c, rspan, cspan));
        }
    }
    out
}

fn layout_grid_children(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], parent: NodeId,
    start_x: f32, start_y: f32, available: f32, parent_idx: usize,
    columns_override: Option<Vec<f32>>, depth: usize,
) -> (f32, f32) {
    let pstyle = l.boxes[parent_idx].style.clone();
    let inner_y = start_y + pstyle.padding.top + pstyle.border_width.top;
    let x = start_x + pstyle.padding.left + pstyle.border_width.left;
    let content_width = (available - pstyle.padding.horizontal() - pstyle.border_width.horizontal()).max(1.0);
    let gap = declared_len(dom, sheets, parent, "gap", pstyle.font_size).unwrap_or(0.0).max(0.0);
    let place_items = declared_string(dom, sheets, parent, "place-items").unwrap_or_default();
    let justify_items = declared_string(dom, sheets, parent, "justify-items").unwrap_or_default();
    let align_x = if place_items.contains("center") || justify_items == "center" { 1 }
        else if justify_items == "end" { 2 } else { 0 };
    let center_y = place_items.contains("center");
    let template = declared_string(dom, sheets, parent, "grid-template").unwrap_or_default();
    let areas_raw = declared_string(dom, sheets, parent, "grid-template-areas")
        .unwrap_or_else(|| if template.contains('"') || template.contains('\'') {
            template.clone()
        } else { String::new() });
    let areas = parse_grid_areas(&areas_raw);
    let template_cols = template.split_once('/').map(|(_, c)| c.trim().to_string())
        .unwrap_or_default();
    let cols_raw = declared_string(dom, sheets, parent, "grid-template-columns")
        .unwrap_or(template_cols);
    let inherited_cols = SUBGRID_COLS.with(|s| s.borrow().clone());
    let cols = columns_override.or(if inherited_cols.is_empty() { None } else { Some(inherited_cols) })
        .unwrap_or_else(|| grid_columns(&cols_raw, content_width, gap));
    let flow_column = declared_string(dom, sheets, parent, "grid-auto-flow")
        .unwrap_or_default().contains("column");
    let rows_raw = declared_string(dom, sheets, parent, "grid-template-rows").unwrap_or_default();
    let declared_rows = if let Some(inner) = rows_raw.strip_prefix("repeat(").and_then(|v| v.strip_suffix(')')) {
        inner.split(',').next().and_then(|n| n.trim().parse::<usize>().ok()).unwrap_or(0)
    } else if rows_raw.is_empty() { 0 } else {
        rows_raw.split_whitespace().count()
    };
    let auto_rows = declared_len(dom, sheets, parent, "grid-auto-rows", pstyle.font_size).unwrap_or(0.0);
    let n = cols.len().max(1);
    let mut items: Vec<FlexItem> = Vec::new();
    for child in dom.children(parent) {
        let Some(tag) = dom.tag(child) else { continue };
        let style = child_style(dom, sheets, child, &pstyle);
        if style.display == Display::None { continue; }
        let box_start = l.boxes.len();
        let run_start = l.runs.len();
        let area_name = declared_string(dom, sheets, child, "grid-area").unwrap_or_default();
        let area = areas.get(&area_name).copied();
        let col_width = area.map(|(_, c, _, cs)| {
            cols.iter().skip(c).take(cs).fold(0.0f32, |a, v| a + v) + gap * (cs - 1) as f32
        }).unwrap_or_else(|| cols[items.len() % cols.len()]);
        let w = declared_len(dom, sheets, child, "width", style.font_size).or(style.width)
            .unwrap_or(col_width).max(1.0);
        let (h, idx) = if is_control(Some(&tag)) {
            let (_, h) = control_size(dom, sheets, child, &style, w);
            let (idx, _) = make_control_box(l, dom, sheets, child, &style, 0.0, 0.0, w, h);
            (h, idx)
        } else if dom.tag(child) == Some("img") {
            let (_, h) = atomic_size(dom, sheets, child, &style, w);
            let idx = l.push_box(Box {
                node: Some(child), x: 0.0, y: 0.0, width: w, height: h,
                style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
            (h, idx)
        } else {
            let idx = l.push_box(Box {
                node: Some(child), x: 0.0, y: 0.0, width: w, height: 0.0,
                style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
            let subgrid = declared_string(dom, sheets, child, "grid-template-columns").as_deref() == Some("subgrid");
            if subgrid { SUBGRID_COLS.with(|s| *s.borrow_mut() = cols.clone()); }
            let (content_h, _) = layout_children(l, dom, sheets, child, 0.0, 0.0, w, idx, None, depth + 1);
            if subgrid { SUBGRID_COLS.with(|s| s.borrow_mut().clear()); }
            let h = declared_len(dom, sheets, child, "height", style.font_size).or(style.height)
                .unwrap_or(content_h + style.padding.vertical() + style.border_width.vertical()).max(1.0);
            l.boxes[idx].height = h;
            (h, idx)
        };
        items.push(FlexItem {
            idx, w, h, boxes: (box_start + 1)..l.boxes.len(),
            runs: run_start..l.runs.len(), grow: 0.0, area,
        });
    }
    if items.is_empty() { return (0.0, x); }
    if declared_string(dom, sheets, parent, "column-count").is_some() && areas.is_empty() {
        let mut column_heights = vec![0.0f32; n];
        let mut assignment: Vec<(usize, usize)> = Vec::with_capacity(items.len());
        let mut row_index = vec![0usize; n];
        for item in &items {
            let best = column_heights.iter().enumerate()
                .map(|(i, h)| (i, h + item.h))
                .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap())
                .map(|(i, _)| i).unwrap_or(0);
            assignment.push((best, row_index[best]));
            column_heights[best] += item.h + gap;
            row_index[best] += 1;
        }
        for (i, item) in items.iter().enumerate() {
            if let Some((r, _, rs, cs)) = item.area {
                let _ = (r, rs, cs);
            }
            let (col, row) = assignment[i];
            let col_offset = cols.iter().take(col).fold(0.0f32, |acc, c| acc + c) + gap * col as f32;
            let cell_w = cols.get(col).copied().unwrap_or(1.0);
            let y_offset: f32 = items.iter().take(i)
                .enumerate()
                .filter(|(j, _)| assignment[*j].0 == col && assignment[*j].1 < row)
                .map(|(_, other)| other.h + gap).sum();
            let bx = x + col_offset + match align_x {
                1 => (cell_w - item.w).max(0.0) * 0.5,
                2 => (cell_w - item.w).max(0.0),
                _ => 0.0,
            };
            let by = inner_y + y_offset;
            l.boxes[item.idx].x = bx;
            l.boxes[item.idx].y = by;
            for j in item.boxes.clone() { l.boxes[j].x += bx; l.boxes[j].y += by; }
            for j in item.runs.clone() { l.runs[j].x += bx; l.runs[j].y += by; }
        }
        let tallest = column_heights.iter().fold(0.0f32, |a, h| a.max(*h));
        return ((tallest - gap).max(1.0), x);
    }
    let row_count = areas.values().map(|(r, _, rs, _)| r + rs).max().unwrap_or(0)
        .max((items.len() + n - 1) / n).max(1);
    let mut row_heights = vec![auto_rows; row_count];
    let flow_rows = if declared_rows > 0 { declared_rows } else { (items.len() + n - 1) / n };
    for (i, item) in items.iter().enumerate() {
        let auto = if flow_column { (i % flow_rows.max(1), i / flow_rows.max(1)) } else { (i / n, i % n) };
        let (row, _, rspan, _) = item.area.unwrap_or((auto.0, auto.1, 1, 1));
        for r in row..(row + rspan).min(row_count) {
            row_heights[r] = row_heights[r].max(item.h / rspan as f32);
        }
    }
    let total: f32 = row_heights.iter().fold(0.0, |a, h| a + h)
        + gap * (row_count - 1) as f32;
    let place_content = declared_string(dom, sheets, parent, "place-content").unwrap_or_default();
    let content_offset = if place_content.contains("center") {
        let parent_h = l.boxes[parent_idx].style.height
            .or_else(|| declared_len(dom, sheets, parent, "height", pstyle.font_size));
        parent_h.map(|h| (h - total).max(0.0) * 0.5).unwrap_or(0.0)
    } else { 0.0 };

    let mut row_y = Vec::with_capacity(row_count + 1);
    let mut cursor = inner_y + content_offset;
    for h in &row_heights {
        row_y.push(cursor);
        cursor += *h + gap;
    }
    row_y.push(cursor);
    for (i, item) in items.iter().enumerate() {
        let auto = if flow_column { (i % flow_rows.max(1), i / flow_rows.max(1)) } else { (i / n, i % n) };
        let (row, col, rspan, cspan) = item.area.unwrap_or((auto.0, auto.1, 1, 1));
        if row >= row_count { continue; }
        let col_offset = cols.iter().take(col).fold(0.0f32, |a, v| a + v) + gap * col as f32;
        let cell_w = cols.iter().skip(col).take(cspan).fold(0.0f32, |a, v| a + v)
            + gap * (cspan - 1) as f32;
        let cell_h = row_y[(row + rspan).min(row_count)] - row_y[row] - gap;
        let bx = x + col_offset + match align_x {
            1 => (cell_w - item.w).max(0.0) * 0.5,
            2 => (cell_w - item.w).max(0.0),
            _ => 0.0,
        };
        let by = row_y[row] + if center_y { (cell_h - item.h).max(0.0) * 0.5 } else { 0.0 };
        l.boxes[item.idx].x = bx;
        l.boxes[item.idx].y = by;
        l.boxes[item.idx].width = cell_w.max(item.w);
        l.boxes[item.idx].height = cell_h.max(item.h);
        for j in item.boxes.clone() { l.boxes[j].x += bx; l.boxes[j].y += by; }
        for j in item.runs.clone() { l.runs[j].x += bx; l.runs[j].y += by; }
    }
    (total + content_offset * 2.0, x)

}

fn emit_text_decoration(
    l: &mut Layout, style: &ComputedStyle, x: f32, y: f32, w: f32, text: &str,
) {
    let deco_style = style.text_decoration_style.clone();
    if style.text_decoration.contains("underline") {
        let uy = y + style.font_size * 1.05;
        match deco_style.as_str() {
            "dashed" => {
                let mut dx = 0.0;
                while dx < w {
                    push_decor(l, x + dx, uy, 5.0f32.min(w - dx), 1.0, style.color);
                    dx += 8.0;
                }
            }
            "dotted" => {
                let mut dx = 0.0;
                while dx < w {
                    push_decor(l, x + dx, uy, 2.0f32.min(w - dx), 2.0, style.color);
                    dx += 4.0;
                }
            }
            "wavy" => {
                let mut dx = 0.0;
                let mut step = 0usize;
                while dx < w {
                    push_decor(l, x + dx, uy + if step % 2 == 0 { 0.0 } else { 2.0 },
                        4.0f32.min(w - dx), 1.0, style.color);
                    dx += 4.0;
                    step += 1;
                }
            }
            _ => {}
        }
    }
    if style.text_emphasis != "none" && !text.is_empty() {
            let mut cursor = x;
            for ch in text.chars().take(40) {
                let cw = measure_styled(&ch.to_string(), style.font_size, style.font_weight >= 600);
                push_decor(l, cursor + cw * 0.5 - 1.0, y - 3.0, 2.0, 2.0, style.color);
                cursor += cw;
            }
    }
}

fn layout_children(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], parent: NodeId,
    start_x: f32, start_y: f32, available: f32, parent_idx: usize,
    list_prefix: Option<String>, depth_counter: usize,
) -> (f32, f32) {
    let pstyle = l.boxes[parent_idx].style.clone();
    let inner_y = start_y + pstyle.padding.top + pstyle.border_width.top;
    let mut y = inner_y;
    let x = start_x + pstyle.padding.left + pstyle.border_width.left;
    let content_width = (available - pstyle.padding.horizontal() - pstyle.border_width.horizontal()).max(1.0);
    if let Some(count) = declared_len(dom, sheets, parent, "column-count", pstyle.font_size) {
        let count = (count as usize).clamp(1, 8);
        let gap = declared_len(dom, sheets, parent, "column-gap", pstyle.font_size)
            .or_else(|| declared_len(dom, sheets, parent, "gap", pstyle.font_size))
            .unwrap_or(0.0).max(0.0);
        let col_w = ((content_width - gap * (count - 1) as f32) / count as f32).max(1.0);
        return layout_grid_children(l, dom, sheets, parent, start_x, start_y, available, parent_idx,
            Some(vec![col_w; count]), depth_counter);
    }
    if declared_string(dom, sheets, parent, "display").as_deref() == Some("grid")
        || declared_string(dom, sheets, parent, "grid-template-columns").as_deref() == Some("subgrid") {
        return layout_grid_children(l, dom, sheets, parent, start_x, start_y, available, parent_idx, None, depth_counter);
    }
    if pstyle.display == Display::Flex {
        return layout_flex_children(l, dom, sheets, parent, start_x, start_y, available, parent_idx, depth_counter);
    }
    let mut inline_buf: Vec<InlineItem> = Vec::new();
    let counter_snapshot = l.counter_values.get(&parent).cloned().unwrap_or_default();
    let mut floats: Vec<FloatRect> = Vec::new();

    if let Some(prefix) = list_prefix {
        inline_buf.push(InlineItem::Text { node: parent, text: prefix, style: pstyle.clone() });
    }
    if let Some(decls) = pseudo_rule(dom, sheets, parent, "before") {
        if let Some(text) = pseudo_content(dom, parent, &decls, &counter_snapshot) {
            inline_buf.push(InlineItem::Text {
                node: parent, text, style: pseudo_style(&pstyle, &decls),
            });
        }
    }

    let flush_inline = |l: &mut Layout, buf: &mut Vec<InlineItem>, y: &mut f32, floats: &[FloatRect]| {
        if buf.is_empty() { return; }
        let nowrap = declared_string(dom, sheets, parent, "white-space").as_deref() == Some("nowrap");
        let (float_l, float_r) = active_float_insets(floats, *y, x, content_width);
        let available = (content_width - float_l - float_r).max(1.0);
        let inline_x = x + float_l;
        let lines = if nowrap {
            let mut items = Vec::new();
            let mut total = 0.0f32;
            let mut height = 0.0f32;
            for (item_idx, item) in buf.iter().enumerate() {
                match item {
                    InlineItem::Text { text, style, .. } => {
                        let w = measure_styled(text, style.font_size, style.font_weight >= 600);
                        total += w;
                        height = height.max(line_height(style));
                        items.push(LineItem { item_idx, text: None, range: None, x_offset: 0.0, advance: w });
                    }
                    InlineItem::Block { style, width, height: h, .. } => {
                        let advance = width + style.margin.horizontal();
                        total += advance;
                        height = height.max(*h + style.margin.vertical());
                        items.push(LineItem { item_idx, text: None, range: None, x_offset: style.margin.left, advance });
                    }
                    InlineItem::Break => {}
                }
            }
            vec![Line { items, width: total, height: height.max(1.0) }]
        } else {
            let break_all = declared_string(dom, sheets, parent, "word-break")
                .map_or(false, |v| v == "break-all" || v == "break-word");
            let hyphens = declared_string(dom, sheets, parent, "hyphens").as_deref() == Some("auto");
            let text_wrap = declared_string(dom, sheets, parent, "text-wrap").unwrap_or_default();
            wrap_inline(buf, available, break_all, hyphens,
                text_wrap == "balance" || text_wrap == "pretty")
        };
        let mut align = pstyle.text_align.trim().to_ascii_lowercase();
        if align == "start" && declared_string(dom, sheets, parent, "direction").as_deref() == Some("rtl") {
            align = "right".into();
        }
        let indent = declared_len(dom, sheets, parent, "text-indent", pstyle.font_size)
            .unwrap_or(0.0).max(0.0);
        let trim = match declared_string(dom, sheets, parent, "text-box-trim").as_deref() {
            Some("trim-both") | Some("trim-start") => (line_height(&pstyle) - pstyle.font_size) * 0.5,
            _ => 0.0,
        };
        let spacing = declared_string(dom, sheets, parent, "letter-spacing")
            .and_then(|v| len_str(&v, pstyle.font_size)).unwrap_or(0.0).max(0.0);
        let shadow = declared_string(dom, sheets, parent, "text-shadow")
            .and_then(|v| parse_shadow(&v));
        for (line_index, line) in lines.into_iter().enumerate() {
            let (font_top, font_bottom, baseline, text_fs) = {
                let ts = line.items.iter().find_map(|li| match &buf[li.item_idx] {
                    InlineItem::Text { style, .. } => Some(style),
                    _ => None,
                }).unwrap_or(&pstyle);
                let th = line_height(ts);
                let top = *y + (line.height - th) * 0.5;
                (top, top + th,
                 line_text_baseline(*y, ts, line.height), ts.font_size)
            };
            let offset = match align.as_str() {
                "center" => ((available - line.width) * 0.5).max(0.0),
                "right" | "end" => (available - line.width).max(0.0),
                _ => 0.0,
            };
            let mut cursor = inline_x + offset + if line_index == 0 { indent } else { 0.0 };
            for li in line.items {
                let original = &buf[li.item_idx];
                match original {
                    InlineItem::Text { node, text: source, style } => {
                        let owned = li.text.clone();
                        let text = if let Some(owned) = &owned {
                            owned.as_str()
                        } else if let Some((start, end)) = li.range {
                            &source[start..end]
                        } else {
                            source.as_str()
                        };
                        let w = measure_styled(&text, style.font_size, style.font_weight >= 600)
                            + spacing * text.chars().count().saturating_sub(1) as f32;
                        let th = line_height(&style);
                        let ry = *y + (line.height - th) * 0.5
                            + (th - style.font_size) * 0.75 - trim;
                        if let Some((dx, dy, _, shadow_color)) = shadow {
                            let sx = cursor + li.x_offset + dx;
                            let sy = ry + dy;
                            let si = l.runs.len();
                            l.runs.push(Run {
                                text: text.to_string(), x: sx, y: sy, width: w, height: th,
                                style: ComputedStyle { color: scale_alpha(shadow_color, 0.45), ..style.clone() },
                                node: *node,
                            });
                            l.boxes[parent_idx].runs.push(si);
                        }
                        let idx = l.runs.len();
                        l.runs.push(Run {
                            text: text.to_string(), x: cursor + li.x_offset, y: ry,
                            width: w, height: th, style: style.clone(), node: *node,
                        });
                        l.boxes[parent_idx].runs.push(idx);
                        emit_text_decoration(l, &style, cursor + li.x_offset, ry, w, &text);
                    }
                    InlineItem::Block { .. } => {
                        let InlineItem::Block { box_idx, style, width, height,
                            x: ox, y: oy, off_y, boxes, runs, shapes, texts } = original.clone() else { unreachable!() };
                        let bx = cursor + li.x_offset;
                        let valign = l.boxes[box_idx].node
                            .and_then(|n| declared_string(dom, sheets, n, "vertical-align"))
                            .unwrap_or_default();
                        let middle = *y + (line.height - height) * 0.5;
                        let by = match valign.as_str() {
                            "top" => *y + style.margin.top,
                            "bottom" => *y + line.height - height - style.margin.bottom,
                            "baseline" => baseline - height - style.margin.bottom,
                            "sub" => baseline - height - style.margin.bottom + text_fs * 0.25,
                            "super" => baseline - height - style.margin.bottom - text_fs * 0.25,
                            "text-top" => font_top - style.margin.top,
                            "text-bottom" => font_bottom - height - style.margin.bottom,
                            "middle" => baseline - text_fs * 0.25 - height * 0.5 - style.margin.top,
                            _ => middle + style.margin.top,
                        } + off_y;
                        let dx = bx - ox;
                        let dy = by - oy;
                        l.boxes[box_idx].x = bx;
                        l.boxes[box_idx].y = by;
                        l.boxes[box_idx].width = width;
                        l.boxes[box_idx].height = height;
                        for i in boxes { l.boxes[i].x += dx; l.boxes[i].y += dy; }
                        for i in runs { l.runs[i].x += dx; l.runs[i].y += dy; }
                        for i in shapes { l.svg_shapes[i].x += dx; l.svg_shapes[i].y += dy; }
                        for i in texts { l.svg_texts[i].x += dx; l.svg_texts[i].y += dy; }
                        for source in l.image_sources.iter_mut().filter(|s| Some(s.node) == l.boxes[box_idx].node) {
                            source.x += dx; source.y += dy;
                        }
                    }
                    InlineItem::Break => {}
                }
                cursor += li.advance;
            }
            *y += line.height.max(1.0);
        }
        buf.clear();
    };

    let options = ctx_options();
    let culling = options.culling;
    let view_top = options.scroll_y - options.viewport_height * 0.25;
    let view_bottom = options.scroll_y + options.viewport_height * 1.25;
    let depth_limit = options.max_depth;
    let children: Vec<NodeId> = dom.children(parent);
    for child in children {
        match &dom.nodes[child].kind {
            ferrum_html::NodeKind::Text(text) => {
                if culling && culled_at(y, line_height(&pstyle), view_top, view_bottom) { continue; }
                inline_buf.extend(text_items(dom, sheets, parent, &pstyle, text.as_str()));
            }
            ferrum_html::NodeKind::Element { tag, .. } => {
                let margin = if culling { inline_margin(dom, child) } else { 0.0 };
                if culling {
                    if let Some(est) = estimated_height(dom, child) {
                        if culled_at(y, est + margin, view_top, view_bottom) {
                            y += est + margin;
                            continue;
                        }
                    }
                    if dom.attr(child, "style").is_some_and(|s| {
                        s.contains("content-visibility:hidden") || s.contains("content-visibility: hidden")
                    }) {
                        y += inline_px(dom, child, "contain-intrinsic-size")
                            .or_else(|| inline_px(dom, child, "height")).unwrap_or(0.0) + margin;
                        continue;
                    }
                }
                let style = child_style(dom, sheets, child, &pstyle);
                if style.display == Display::None { continue; }
                if let Some(cv) = declared_string(dom, sheets, child, "content-visibility") {
                    if cv == "hidden" || (cv == "auto" && culling
                        && culled_at(y, estimated_height(dom, child).unwrap_or(0.0), view_top, view_bottom)) {
                        y += inline_px(dom, child, "contain-intrinsic-size")
                            .or_else(|| inline_px(dom, child, "height")).unwrap_or(0.0)
                            + style.margin.vertical();
                        continue;
                    }
                }
                if matches!(style.display, Display::Inline | Display::InlineBlock) {
                    collect_inline(l, dom, sheets, child, &pstyle, &mut inline_buf, content_width, child, depth_counter);
                    continue;
                }
                flush_inline(l, &mut inline_buf, &mut y, &floats);

                let mut style = style;
                let tag = tag.as_str();
                let is_list = tag == "ul" || tag == "ol";
                if is_list { style.padding.left += 24.0; }
                let mut prefix = if tag == "li" && matches!(dom.tag(parent), Some("ul" | "ol")) {
                    let kind = declared_string(dom, sheets, parent, "list-style-type").unwrap_or_default();
                    Some(list_marker(dom, parent, child, dom.tag(parent) == Some("ol"), &kind))
                } else { None };
                if tag == "li" {
                    if let Some(decls) = pseudo_rule(dom, sheets, child, "marker") {
                        let values = l.counter_values.get(&child).cloned().unwrap_or_default();
                        if let Some(custom) = pseudo_content(dom, child, &decls, &values) { prefix = Some(custom); }
                    }
                }
                if tag == "li"
                    && declared_string(dom, sheets, parent, "list-style-position").as_deref() != Some("inside") {
                    style.padding.left += 18.0;
                }

                let box_sizing = declared_string(dom, sheets, child, "box-sizing").unwrap_or_default();
                let extra_w = if box_sizing == "content-box" {
                    style.padding.horizontal() + style.border_width.horizontal()
                } else { 0.0 };
                let percentile_w = declared_percent(dom, sheets, child, "width")
                    .map(|p| p / 100.0 * content_width);
                let declared_width = declared_len(dom, sheets, child, "width", style.font_size);
                let percentile_max = declared_percent(dom, sheets, child, "max-width")
                    .map(|p| p / 100.0 * content_width);
                let declared_max = declared_len(dom, sheets, child, "max-width", style.font_size);
                let max_width = percentile_max.or(declared_max).or(style.max_width).unwrap_or(f32::MAX);
                let min_width = declared_len(dom, sheets, child, "min-width", style.font_size)
                    .or(style.min_width).unwrap_or(0.0);
                let mut box_width = percentile_w.or(declared_width).or(style.width)
                    .unwrap_or(content_width - style.margin.horizontal())
                    .min(max_width)
                    .max(min_width)
                    .max(1.0) + extra_w;
                let (auto_left, auto_right) = auto_margins(dom, sheets, child);
                let free = (content_width - box_width - style.margin.horizontal()).max(0.0);
                let margin_left = if auto_left { free * 0.5 } else { style.margin.left };
                if auto_left && auto_right && box_width >= content_width {
                    box_width = content_width.max(1.0);
                }
                let position_kind = declared_string(dom, sheets, child, "position").unwrap_or_default();
                let absolute = position_kind == "absolute" || position_kind == "fixed";
                let sticky = position_kind == "sticky";
                let offset_left = inset_len(dom, sheets, child, "left", style.font_size);
                let offset_right = inset_len(dom, sheets, child, "right", style.font_size);
                let offset_top = inset_len(dom, sheets, child, "top", style.font_size);
                let offset_bottom = inset_len(dom, sheets, child, "bottom", style.font_size);
                let (rel_dx, rel_dy) = if position_kind == "relative" || sticky {
                    (offset_left.unwrap_or(0.0) - offset_right.unwrap_or(0.0),
                     offset_top.unwrap_or(0.0) - offset_bottom.unwrap_or(0.0))
                } else { (0.0, 0.0) };
                if sticky { l.sticky.push((child, rel_dx, rel_dy)); }
                let (origin_x, origin_y, origin_w, origin_h) = positioned_ancestor_rect(
                    l, dom, sheets, parent, (x, y, content_width, 0.0));
                // With both horizontal insets and an auto width the box spans
                // the gap between them inside the containing block.
                if absolute && offset_left.is_some() && offset_right.is_some()
                    && declared_width.is_none() && percentile_w.is_none() && style.width.is_none() {
                    box_width = (origin_w - offset_left.unwrap_or(0.0)
                        - offset_right.unwrap_or(0.0)).max(1.0);
                }
                let static_x = x + margin_left;
                let static_y = y + style.margin.top;
                // Unset insets keep the box at its static-flow position.
                let abs_x = if let Some(left) = offset_left {
                    origin_x + left
                } else if let Some(right) = offset_right {
                    origin_x + (origin_w - box_width - right).max(0.0)
                } else { static_x };
                let abs_y = if let Some(top) = offset_top {
                    origin_y + top
                } else { static_y };
                let fit_bottom = absolute && offset_top.is_none() && offset_bottom.is_some();
                let box_x = if absolute { abs_x } else { static_x };
                let box_y = if absolute { abs_y } else { static_y };

                let float_kind = declared_string(dom, sheets, child, "float").unwrap_or_default();
                if float_kind == "left" || float_kind == "right" {
                    let (fl, fr) = active_float_insets(&floats, y, x, content_width);
                    let fx = if float_kind == "left" {
                        (x + fl).min(x + content_width - box_width).max(x)
                    } else {
                        (x + content_width - fr - box_width).max(x + fl).min(x + content_width - box_width)
                    };
                    let fy = y + style.margin.top;
                    let idx = l.push_box(Box {
                        node: Some(child), x: fx, y: fy, width: box_width, height: 0.0,
                        style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                    l.boxes[parent_idx].children.push(idx);
                    let (content_h, _) = layout_children(l, dom, sheets, child, fx, fy, box_width, idx, None, depth_counter + 1);
                    l.boxes[idx].height = style.height.unwrap_or(
                        content_h + style.padding.vertical() + style.border_width.vertical()).max(1.0);
                    let bottom = fy + l.boxes[idx].height + style.margin.bottom;
                    floats.push(FloatRect {
                        left: float_kind == "left",
                        edge: if float_kind == "left" { fx + box_width + 4.0 } else { fx - 4.0 },
                        top: fy, bottom,
                    });
                    continue;
                }

                if tag == "iframe" {
                    let (w, h) = iframe_size(dom, child);
                    let idx = make_iframe_box(l, dom, child, &style, box_x, box_y, w, h);
                    l.boxes[parent_idx].children.push(idx);
                    y += h + style.margin.vertical();
                    continue;
                }

                if tag == "canvas" {
                    // Atomic replaced element sized by width/height attributes
                    // unless CSS overrides them.
                    let attr = |name: &str, default: f32| -> f32 {
                        dom.attr(child, name).and_then(|v| v.trim().parse::<f32>().ok())
                            .unwrap_or(default).max(1.0)
                    };
                    let w = style.width.or(declared_len(dom, sheets, child, "width", style.font_size))
                        .unwrap_or_else(|| attr("width", 300.0)).max(1.0);
                    let h = style.height.or(declared_len(dom, sheets, child, "height", style.font_size))
                        .unwrap_or_else(|| attr("height", 150.0)).max(1.0);
                    let idx = l.push_box(Box {
                        node: Some(child), x: box_x, y: box_y, width: w, height: h,
                        style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                    l.boxes[parent_idx].children.push(idx);
                    y += h + style.margin.vertical();
                    continue;
                }

                if tag == "svg" {
                    let w = style.width.or(declared_len(dom, sheets, child, "width", style.font_size))
                        .unwrap_or_else(|| svg_num(dom, child, "width", 300.0)).max(1.0);
                    let h = style.height.or(declared_len(dom, sheets, child, "height", style.font_size))
                        .unwrap_or_else(|| svg_num(dom, child, "height", 150.0)).max(1.0);
                    let idx = l.push_box(Box {
                        node: Some(child), x: box_x, y: box_y, width: w, height: h,
                        style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                    l.boxes[parent_idx].children.push(idx);
                    collect_svg(l, dom, child, box_x, box_y, w, h);
                    y += h + style.margin.vertical();
                    continue;
                }

                if is_control(Some(&tag)) {
                    let (_, h) = control_size(dom, sheets, child, &style, box_width);
                    let (control_idx, _) = make_control_box(l, dom, sheets, child, &style, box_x, box_y, box_width, h);
                    l.boxes[parent_idx].children.push(control_idx);
                    y += h + style.margin.vertical();
                    continue;
                }

                if tag == "table" {
                    let table_idx = l.push_box(Box {
                        node: Some(child), x: box_x, y: box_y, width: box_width, height: 0.0,
                        style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                    l.boxes[parent_idx].children.push(table_idx);
                    let ix = box_x + style.padding.left + style.border_width.left;
                    let iy = box_y + style.padding.top + style.border_width.top;
                    let iw = (box_width - style.padding.horizontal() - style.border_width.horizontal()).max(1.0);
                    let table_h = layout_table(l, dom, sheets, child, &style, ix, iy, iw, table_idx);
                    l.boxes[table_idx].height = table_h + style.padding.vertical() + style.border_width.vertical();
                    y += l.boxes[table_idx].height + style.margin.vertical();
                    continue;
                }

                let decorations_start = l.boxes.len();
                // Soft shadow: several translucent boxes behind elevated cards.
                let mut shadows: Vec<usize> = Vec::new();
                if let Some((sx, sy, blur, color)) = declared_string(dom, sheets, child, "box-shadow")
                    .and_then(|v| parse_shadow(&v)) {
                    for layer in (1..=3).rev() {
                        let scale = layer as f32 / 3.0;
                        let mut shadow_style = ComputedStyle::default();
                        shadow_style.display = Display::None;
                        shadow_style.background = scale_alpha(color, 0.06 + (3 - layer) as f32 * 0.05);
                        shadows.push(l.push_box(Box {
                            node: None,
                            x: box_x + sx * scale, y: box_y + sy * scale,
                            width: box_width + blur * (1.0 - scale) * 0.6, height: 0.0,
                            style: shadow_style, children: Vec::new(), runs: Vec::new(), z_index: 0,
                        }));
                    }
                } else if (style.background >> 24) != 0 && style.border_radius > 0.0 {
                    let mut shadow_style = ComputedStyle::default();
                    shadow_style.display = Display::None;
                    shadow_style.background = 0x3300_0000;
                    shadows.push(l.push_box(Box {
                        node: None, x: box_x + 3.0, y: box_y + 4.0,
                        width: box_width, height: 0.0,
                        style: shadow_style, children: Vec::new(), runs: Vec::new(), z_index: 0,
                    }));
                }

                let bg_raw = resolve_vars(&style.background_image, &css_variables(sheets));
                if bg_raw.starts_with("image-set(") {
                    let candidates = parse_image_candidates(&bg_raw);
                    let chosen = choose_source(&candidates, l.width);
                    l.image_sources.push(ImageSourceRequest {
                        node: child, x: box_x, y: box_y, width: box_width, height: 1.0,
                        candidates, chosen,
                    });
                }
                let gradient = parse_gradient(&resolve_vars(&style.background_image,
                    &css_variables(sheets))).map(|(horizontal, stops)| {
                    let i = l.gradients.len();
                    l.gradients.push(GradientRequest {
                        node: child, x: box_x, y: box_y, width: box_width, height: 1.0,
                        horizontal, stops: stops.clone(),
                    });
                    (i, horizontal, stops)
                });
                let mut gradient_strips: Vec<usize> = Vec::new();
                if gradient.is_some() {
                    for _ in 0..512 {
                        let mut strip_style = ComputedStyle::default();
                        strip_style.display = Display::None;
                        gradient_strips.push(l.push_box(Box {
                            node: None, x: 0.0, y: 0.0, width: 0.0, height: 0.0,
                            style: strip_style, children: Vec::new(), runs: Vec::new(), z_index: 0,
                        }));
                    }
                }

                let idx = l.push_box(Box {
                    node: Some(child), x: box_x, y: box_y, width: box_width, height: 0.0,
                    style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                });
                l.boxes[parent_idx].children.push(idx);
                l.boxes[idx].z_index = declared_len(dom, sheets, child, "z-index", style.font_size)
                    .unwrap_or(0.0) as i32;
                let bg_index = extract_url(&style.background_image).map(|url| {
                    let i = l.background_images.len();
                    l.background_images.push(BackgroundImage {
                        url: url.to_string(), node: child,
                        x: box_x, y: box_y, width: box_width, height: 1.0,
                        size: declared_string(dom, sheets, child, "background-size").unwrap_or_default(),
                        position: declared_string(dom, sheets, child, "background-position").unwrap_or_default(),
                    });
                    i
                });
                let runs_before = l.runs.len();
                let (float_l, float_r) = if absolute {
                    (0.0, 0.0)
                } else {
                    active_float_insets(&floats, box_y, x, content_width)
                };
                let inner_shift = float_l.min(box_width);
                let inner_width = (box_width - float_l - float_r).max(1.0);
                let next_depth = depth_counter + 1;
                let (h, _) = if next_depth >= depth_limit {
                    (estimated_height(dom, child).unwrap_or_else(|| {
                        dom.text_content(child).len() as f32 / box_width.max(1.0)
                            * style.font_size * 0.55 + line_height(&style)
                    }), x)
                } else {
                    layout_children(l, dom, sheets, child,
                        box_x + inner_shift, box_y, inner_width, idx, prefix, next_depth)
                };
                let declared_height = declared_len(dom, sheets, child, "height", style.font_size);
                let extra_h = if box_sizing == "content-box" {
                    style.padding.vertical() + style.border_width.vertical()
                } else { 0.0 };
                let ratio_h = aspect_height(dom, sheets, child, box_width);
                let final_h = style.height.or(declared_height)
                    .map(|v| v + extra_h)
                    .or(ratio_h)
                    .unwrap_or(h + style.padding.vertical() + style.border_width.vertical())
                    .max(1.0);
                l.boxes[idx].height = final_h;
                remember_height(dom, child, final_h);
                if tag == "ruby" {
                    let mut base = String::new();
                    let mut annotations = Vec::new();
                    for g in dom.children(child) {
                        match dom.tag(g) {
                            Some("rt") => annotations.push(dom.text_content(g)),
                            Some("rp") => {}
                            _ => base.push_str(&dom.text_content(g)),
                        }
                    }
                    for annotation in annotations {
                        l.ruby.push(RubyRequest {
                            node: child, x: box_x, y: box_y,
                            base: base.clone(), annotation,
                        });
                    }
                }
                if tag == "math" {
                    l.math.push(MathRequest {
                        node: child, x: box_x, y: box_y, width: box_width, height: final_h,
                    });
                }
                let border_style = declared_string(dom, sheets, child, "border-style").unwrap_or_default();
                let dashed = matches!(border_style.as_str(), "dashed" | "dotted");
                if dashed { l.boxes[idx].style.border_width = Edge::default(); }
                if let Some(i) = bg_index { l.background_images[i].height = final_h; }
                for source in l.image_sources.iter_mut().filter(|s| s.node == child && s.height <= 1.0) {
                    source.height = final_h;
                }
                if let Some((i, horizontal, stops)) = &gradient {
                    l.gradients[*i].height = final_h;
                    let pixels = if *horizontal { box_width.ceil() as usize } else { final_h.ceil() as usize };
                    let n = pixels.min(512).max(1);
                    for (step, strip) in gradient_strips.iter().enumerate() {
                        let b = &mut l.boxes[*strip];
                        if step >= n {
                            b.width = 0.0; b.height = 0.0;
                            continue;
                        }
                        let t = step as f32 / (n - 1).max(1) as f32;
                        let mut left = stops[0];
                        let mut right = stops[stops.len() - 1];
                        for pair in stops.windows(2) {
                            if t >= pair[0].0 && t <= pair[1].0 { left = pair[0]; right = pair[1]; break; }
                        }
                        let span = (right.0 - left.0).max(0.001);
                        let k = ((t - left.0) / span).clamp(0.0, 1.0);
                        b.style.background = lerp_color(left.1, right.1, k);
                        if *horizontal {
                            b.x = box_x + step as f32;
                            b.y = box_y;
                            b.width = 1.0;
                            b.height = final_h;
                        } else {
                            b.x = box_x;
                            b.y = box_y + step as f32;
                            b.width = box_width;
                            b.height = 1.0;
                        }
                    }
                }
                if let Some(raw) = declared_string(dom, sheets, child, "clip-path") {
                    let amount = raw.split(|c: char| !c.is_ascii_digit() && c != '.')
                        .filter(|v| !v.is_empty())
                        .filter_map(|v| v.parse::<f32>().ok())
                        .next().unwrap_or(0.0);
                    let kind = if raw.starts_with("circle") { "circle" }
                        else if raw.starts_with("inset") { "inset" }
                        else { "none" };
                    if kind != "none" {
                        l.clips.push(ClipRequest {
                            node: child, x: box_x, y: box_y,
                            width: box_width, height: final_h,
                            kind: kind.into(), amount,
                        });
                        let bg = {
                            let b = l.boxes[parent_idx].style.background;
                            if (b >> 24) != 0 { b } else { 0xfff5_f5f5 }
                        };
                        let mut cover = ComputedStyle::default();
                        cover.display = Display::None;
                        cover.background = bg;
                        if kind == "inset" {
                            for (cx, cy, cw, ch) in [
                                (box_x, box_y, box_width, amount),
                                (box_x, box_y + final_h - amount, box_width, amount),
                                (box_x, box_y, amount, final_h),
                                (box_x + box_width - amount, box_y, amount, final_h),
                            ] {
                                l.push_box(Box {
                                    node: None, x: cx, y: cy, width: cw.max(0.0), height: ch.max(0.0),
                                    style: cover.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                                });
                            }
                        } else {
                            let r = amount.max(1.0).min(box_width * 0.5).min(final_h * 0.5);
                            for step in 0..6 {
                                let h = r / 6.0;
                                let w = (6.0 - step as f32) * h;
                                for (cx, cy) in [
                                    (box_x, box_y + step as f32 * h),
                                    (box_x + box_width - w, box_y + step as f32 * h),
                                    (box_x, box_y + final_h - (step as f32 + 1.0) * h),
                                    (box_x + box_width - w, box_y + final_h - (step as f32 + 1.0) * h),
                                ] {
                                    l.push_box(Box {
                                        node: None, x: cx, y: cy, width: w, height: h,
                                        style: cover.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                                    });
                                }
                            }
                        }
                    }
                }
                if let Some(raw) = declared_string(dom, sheets, child, "mask-image") {
                    if let Some((horizontal, stops)) = parse_gradient(&resolve_vars(&raw, &css_variables(sheets))) {
                        l.masks.push(MaskRequest {
                            node: child, x: box_x, y: box_y,
                            width: box_width, height: final_h, horizontal, stops,
                        });
                    }
                }
                if let Some(mode) = declared_string(dom, sheets, child, "writing-mode") {
                    if mode.starts_with("vertical") {
                        l.writing_modes.push(WritingModeRequest {
                            node: child, x: box_x, y: box_y,
                            width: box_width, height: final_h, mode,
                        });
                    }
                }
                if let Some(name) = declared_string(dom, sheets, child, "view-transition-name") {
                    if name != "none" {
                        l.view_transitions.push(ViewTransitionRequest {
                            node: child, name, x: box_x, y: box_y,
                            width: box_width, height: final_h,
                        });
                    }
                }
                let behavior = declared_string(dom, sheets, child, "scroll-behavior").unwrap_or_default();
                let margin_top = declared_len(dom, sheets, child, "scroll-margin-top", style.font_size)
                    .unwrap_or(0.0);
                if !behavior.is_empty() || margin_top > 0.0 {
                    l.scrolls.push(ScrollRequest {
                        node: child, x: box_x, y: box_y,
                        width: box_width, height: final_h, behavior, margin_top,
                    });
                }
                let snap_type = declared_string(dom, sheets, child, "scroll-snap-type").unwrap_or_default();
                let snap_align = declared_string(dom, sheets, child, "scroll-snap-align").unwrap_or_default();
                if !snap_type.is_empty() || !snap_align.is_empty() {
                    l.scroll_snaps.push(ScrollSnapRequest {
                        node: child, x: box_x, y: box_y,
                        width: box_width, height: final_h,
                        snap_type, align: snap_align,
                    });
                }
                if let Some(raw) = declared_string(dom, sheets, child, "animation") {
                    let mut tokens = raw.split_whitespace();
                    let name = tokens.next().unwrap_or("").to_string();
                    let duration = tokens.find_map(|t| t.strip_suffix('s').and_then(|v| v.parse::<f32>().ok()))
                        .unwrap_or(0.0);
                    let frames = sheets.iter().rev()
                        .flat_map(|sheet| sheet.keyframes.iter())
                        .find(|k| k.name == name);
                    let start = frames.and_then(|k| k.steps.first())
                        .map(|(_, decls)| decls.clone()).unwrap_or_default();
                    let end = frames.and_then(|k| k.steps.last())
                        .map(|(_, decls)| decls.clone()).unwrap_or_default();
                    let easing = declared_string(dom, sheets, child, "animation-timing-function")
                        .unwrap_or_else(|| "ease".into());
                    l.animations.push(AnimationRequest {
                        node: child, name, duration, start, end, is_transition: false, easing,
                    });
                }
                if let Some(raw) = declared_string(dom, sheets, child, "transition") {
                    let property = raw.split_whitespace().next().unwrap_or("all").to_string();
                    let duration = raw.split_whitespace()
                        .find_map(|t| t.strip_suffix('s').and_then(|v| v.parse::<f32>().ok()))
                        .unwrap_or(0.0);
                    let easing = raw.split_whitespace()
                        .find(|t| t.starts_with("ease") || t.starts_with("linear") || t.starts_with("step"))
                        .unwrap_or("ease").to_string();
                    l.animations.push(AnimationRequest {
                        node: child, name: property, duration,
                        start: Vec::new(), end: Vec::new(), is_transition: true, easing,
                    });
                }
                if let Some(raw) = declared_string(dom, sheets, child, "filter") {
                    let numbers: Vec<f32> = raw.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
                        .filter(|v| !v.is_empty())
                        .filter_map(|v| v.parse::<f32>().ok())
                        .collect();
                    let amount = numbers.first().copied().unwrap_or(1.0);
                    let kind = if raw.starts_with("grayscale") { "grayscale" }
                        else if raw.starts_with("blur") { "blur" }
                        else if raw.starts_with("drop-shadow") { "drop-shadow" }
                        else { "none" };
                    if kind != "none" {
                        let color = raw.split_whitespace().find_map(parse_css_color).unwrap_or(0x6600_0000);
                        l.filters.push(FilterRequest {
                            node: child, x: box_x, y: box_y,
                            width: box_width, height: final_h,
                            kind: kind.into(), amount,
                            params: numbers, color,
                        });
                    }
                }
                if let Some(mode) = declared_string(dom, sheets, child, "mix-blend-mode") {
                    if mode == "multiply" || mode == "screen" {
                        l.blends.push(BlendRequest {
                            node: child, x: box_x, y: box_y,
                            width: box_width, height: final_h, mode,
                        });
                    }
                }
                if let Some(backdrop) = declared_string(dom, sheets, child, "backdrop-filter") {
                    if backdrop.starts_with("blur") {
                        let mut glass = ComputedStyle::default();
                        glass.display = Display::None;
                        let blur = backdrop.split(|c: char| !c.is_ascii_digit())
                            .filter_map(|v| v.parse::<f32>().ok()).next().unwrap_or(4.0);
                        glass.background = scale_alpha(0xffff_ffff, (0.10 + blur.min(10.0) * 0.02).min(0.35));
                        l.push_box(Box {
                            node: None, x: box_x, y: box_y, width: box_width, height: final_h,
                            style: glass, children: Vec::new(), runs: Vec::new(), z_index: 0,
                        });
                    }
                }
                let overflow_mode = declared_string(dom, sheets, child, "overflow").unwrap_or_default();
                if matches!(overflow_mode.as_str(), "auto" | "scroll") && h > final_h + 1.0 {
                    let mut track = ComputedStyle::default();
                    track.display = Display::None;
                    track.background = 0xffd8_d8d8;
                    l.push_box(Box {
                        node: None, x: box_x + box_width - 8.0, y: box_y,
                        width: 8.0, height: final_h, style: track.clone(),
                        children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                    let thumb_h = (final_h * final_h / h).max(10.0).min(final_h);
                    track.background = 0xff88_8888;
                    l.push_box(Box {
                        node: None, x: box_x + box_width - 8.0, y: box_y,
                        width: 8.0, height: thumb_h, style: track,
                        children: Vec::new(), runs: Vec::new(), z_index: 0,
                    });
                }
                for s in &shadows {
                    l.boxes[*s].height = final_h;
                }
                // `draw_box` only paints axis-aligned rectangles. Approximate
                // border-radius by masking the four corners with the parent's
                // background after the card itself has been painted.
                if style.border_radius >= 1.0 && (style.background >> 24) != 0 {
                    let parent_bg = {
                        let bg = l.boxes[parent_idx].style.background;
                        if (bg >> 24) != 0 { bg } else { 0xfff5_f5f5 }
                    };
                    let radius = style.border_radius.min(box_width * 0.5).min(final_h * 0.5);
                    let steps = 6.0f32;
                    let step = radius / steps;
                    for i in 0..6 {
                        let wi = (steps - i as f32) * step;
                        let top = box_y + i as f32 * step;
                        let bottom = box_y + final_h - (i as f32 + 1.0) * step;
                        for (cx, cy) in [
                            (box_x, top), (box_x + box_width - wi, top),
                            (box_x, bottom), (box_x + box_width - wi, bottom),
                        ] {
                            let mut cover = ComputedStyle::default();
                            cover.display = Display::None;
                            cover.background = parent_bg;
                            l.push_box(Box {
                                node: None, x: cx, y: cy, width: wi, height: step,
                                style: cover, children: Vec::new(), runs: Vec::new(), z_index: 0,
                            });
                        }
                    }
                }
                if dashed {
                    emit_dashed_border(l, box_x, box_y, box_width, final_h,
                        style.border_color, border_style == "dotted", style.border_width.top.max(1.0));
                }
                if let Some(outline) = declared_string(dom, sheets, child, "outline") {
                    let thickness = outline.split_whitespace()
                        .find_map(|p| p.strip_suffix("px").and_then(|v| v.parse::<f32>().ok()))
                        .unwrap_or(1.0).max(1.0);
                    let color = parse_css_color(&resolve_vars(&outline, &css_variables(sheets)))
                        .or_else(|| outline.split_whitespace().find_map(parse_css_color))
                        .unwrap_or(style.color);
                    let mut os = ComputedStyle::default();
                    os.display = Display::None;
                    os.background = color;
                    for (bx, by, bw, bh) in [
                        (box_x - thickness, box_y - thickness, box_width + 2.0 * thickness, thickness),
                        (box_x - thickness, box_y + final_h, box_width + 2.0 * thickness, thickness),
                        (box_x - thickness, box_y, thickness, final_h),
                        (box_x + box_width, box_y, thickness, final_h),
                    ] {
                        l.push_box(Box {
                            node: None, x: bx, y: by, width: bw, height: bh,
                            style: os.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                        });
                    }
                }
                if let Some((_, dy, blur, color)) = declared_string(dom, sheets, child, "box-shadow")
                    .and_then(|v| inset_shadow(&v)) {
                    let depth = (blur.max(dy.abs()) + 6.0).min(24.0);
                    let mut shade = ComputedStyle::default();
                    shade.display = Display::None;
                    for layer in 0..3 {
                        shade.background = scale_alpha(color, 0.16 - layer as f32 * 0.04);
                        let inset = depth * (layer + 1) as f32 / 3.0;
                        for (bx, by, bw, bh) in [
                            (box_x, box_y, box_width, inset),
                            (box_x, box_y + final_h - inset, box_width, inset),
                            (box_x, box_y, inset, final_h),
                            (box_x + box_width - inset, box_y, inset, final_h),
                        ] {
                            l.push_box(Box {
                                node: None, x: bx, y: by, width: bw.max(0.0), height: bh.max(0.0),
                                style: shade.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                            });
                        }
                    }
                }
                if fit_bottom {
                    let target_y = origin_y + (origin_h - final_h - offset_bottom.unwrap_or(0.0)).max(0.0);
                    let dy = target_y - box_y;
                    for b in l.boxes[decorations_start..].iter_mut() { b.y += dy; }
                    for r in l.runs[runs_before..].iter_mut() { r.y += dy; }
                    for r in l.background_images.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.gradients.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.clips.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.masks.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.blends.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.filters.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.scrolls.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.scroll_snaps.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.writing_modes.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.view_transitions.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.image_sources.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                    for r in l.anchors.iter_mut().filter(|r| r.node == child) { r.y += dy; }
                }
                if rel_dx != 0.0 || rel_dy != 0.0 {
                    for b in l.boxes[idx..].iter_mut() { b.x += rel_dx; b.y += rel_dy; }
                    for r in l.runs[runs_before..].iter_mut() { r.x += rel_dx; r.y += rel_dy; }
                }
                if !absolute { y += final_h + style.margin.vertical(); }
            }
            _ => {}
        }
    }
    if let Some(decls) = pseudo_rule(dom, sheets, parent, "after") {
        if let Some(text) = pseudo_content(dom, parent, &decls, &counter_snapshot) {
            inline_buf.push(InlineItem::Text {
                node: parent, text, style: pseudo_style(&pstyle, &decls),
            });
        }
    }
    flush_inline(l, &mut inline_buf, &mut y, &floats);
    (y - inner_y, x)
}

fn list_marker(dom: &Dom, parent: NodeId, child: NodeId, ordered: bool, kind: &str) -> String {
    let mut n = dom.attr(parent, "start")
        .and_then(|v| v.parse::<usize>().ok()).unwrap_or(1);
    for sibling in dom.children(parent) {
        if sibling == child { break; }
        if dom.tag(sibling) == Some("li") { n += 1; }
    }
    if ordered {
        match kind {
            "lower-alpha" | "lower-latin" => format!("{}. ", alpha_marker(n, false)),
            "upper-alpha" | "upper-latin" => format!("{}. ", alpha_marker(n, true)),
            "lower-roman" => format!("{}. ", roman_marker(n, false)),
            "upper-roman" => format!("{}. ", roman_marker(n, true)),
            "none" => "  ".into(),
            _ => format!("{n}. "),
        }
    } else {
        match kind {
            "square" => "■ ".into(),
            "circle" => "○ ".into(),
            "none" => "  ".into(),
            _ => "• ".into(),
        }
    }
}

fn roman_marker(n: usize, upper: bool) -> String {
    const TABLE: [(u32, &str); 13] = [
        (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"),
        (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i"),
    ];
    let mut value = n.min(3999) as u32;
    let mut out = String::new();
    for &(amount, glyph) in &TABLE {
        while value >= amount {
            out.push_str(glyph);
            value -= amount;
        }
    }
    if upper { out.to_uppercase() } else { out }
}

fn alpha_marker(n: usize, upper: bool) -> String {
    let mut out = Vec::new();
    let mut value = n;
    loop {
        value -= 1;
        out.push((b'a' + (value % 26) as u8) as char);
        value /= 26;
        if value == 0 { break; }
    }
    out.reverse();
    let text: String = out.into_iter().collect();
    if upper { text.to_uppercase() } else { text }
}

fn parse_image_candidates(raw: &str) -> Vec<(String, Option<f32>)> {
    raw.split(',').filter_map(|part| {
        let part = part.trim();
        let part = part.strip_prefix("image-set(").unwrap_or(part);
        let mut tokens = part.split_whitespace();
        let url = tokens.next()?.trim_matches('"').trim_matches('\'').trim_matches(')').to_string();
        if url.is_empty() || url == "image-set(" { return None; }
        let descriptor = tokens.next().and_then(|v| v.trim_end_matches("x").trim_end_matches("w").parse::<f32>().ok());
        Some((url, descriptor))
    }).collect()
}

fn choose_source(candidates: &[(String, Option<f32>)], viewport: f32) -> String {
    let width_sources: Vec<&(String, Option<f32>)> = candidates.iter()
        .filter(|(_, d)| d.is_some_and(|v| v > 10.0)).collect();
    if !width_sources.is_empty() {
        let mut best = width_sources[0];
        for candidate in &width_sources {
            if candidate.1.unwrap_or(0.0) >= viewport && best.1.unwrap_or(0.0) < viewport {
                best = candidate;
            }
        }
        return best.0.clone();
    }
    candidates.first().map(|(u, _)| u.clone()).unwrap_or_default()
}

fn collect_inline(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId,
    inherited: &ComputedStyle, items: &mut Vec<InlineItem>, available: f32,
    decl_source: NodeId, depth: usize,
) {
    let counter_snapshot = l.counter_values.get(&decl_source).cloned().unwrap_or_default();
    match &dom.nodes[node].kind {
        ferrum_html::NodeKind::Text(text) => {
            items.extend(text_items(dom, sheets, decl_source, inherited, text.as_str()));
        }
        ferrum_html::NodeKind::Element { tag, .. } => {
            if tag.as_str() == "br" { items.push(InlineItem::Break); return; }
            let style = child_style(dom, sheets, node, inherited);
            if style.display == Display::None { return; }
            if dom.tag(node) == Some("ruby") {
                let mut base = String::new();
                let mut annotations = Vec::new();
                for c in dom.children(node) {
                    match dom.tag(c) {
                        Some("rt") => annotations.push(dom.text_content(c)),
                        Some("rp") => {}
                        _ => base.push_str(&dom.text_content(c)),
                    }
                }
                for annotation in annotations {
                    l.ruby.push(RubyRequest {
                        node, x: 0.0, y: 0.0, base: base.clone(), annotation,
                    });
                }
            }
            if dom.tag(node) == Some("math") {
                let (w, h) = atomic_size(dom, sheets, node, &style, available);
                l.math.push(MathRequest { node, x: 0.0, y: 0.0, width: w, height: h });
            }
            if dom.tag(node) == Some("svg") {
                let w = style.width.or(declared_len(dom, sheets, node, "width", style.font_size))
                    .unwrap_or_else(|| svg_num(dom, node, "width", 300.0)).max(1.0);
                let h = style.height.or(declared_len(dom, sheets, node, "height", style.font_size))
                    .unwrap_or_else(|| svg_num(dom, node, "height", 150.0)).max(1.0);
                let run_start = l.runs.len();
                let idx = l.push_box(Box {
                    node: Some(node), x: 0.0, y: 0.0, width: w, height: h,
                    style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                });
                let box_start = l.boxes.len();
                let shape_start = l.svg_shapes.len();
                let text_start = l.svg_texts.len();
                collect_svg(l, dom, node, 0.0, 0.0, w, h);
                items.push(InlineItem::Block {
                    box_idx: idx, style: style.clone(), width: w, height: h,
                    x: 0.0, y: 0.0, off_y: 0.0, boxes: box_start..l.boxes.len(), runs: run_start..l.runs.len(),
                    shapes: shape_start..l.svg_shapes.len(), texts: text_start..l.svg_texts.len(),
                });
                return;
            }
            if dom.tag(node) == Some("canvas") {
                // Atomic replaced element: width/height attributes with CSS override.
                let attr = |name: &str, default: f32| -> f32 {
                    dom.attr(node, name).and_then(|v| v.trim().parse::<f32>().ok())
                        .unwrap_or(default).max(1.0)
                };
                let w = style.width.or(declared_len(dom, sheets, node, "width", style.font_size))
                    .unwrap_or_else(|| attr("width", 300.0)).max(1.0);
                let h = style.height.or(declared_len(dom, sheets, node, "height", style.font_size))
                    .unwrap_or_else(|| attr("height", 150.0)).max(1.0);
                let run_start = l.runs.len();
                let idx = l.push_box(Box {
                    node: Some(node), x: 0.0, y: 0.0, width: w, height: h,
                    style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
                });
                let box_start = l.boxes.len();
                items.push(InlineItem::Block {
                    box_idx: idx, style: style.clone(), width: w, height: h,
                    x: 0.0, y: 0.0, off_y: 0.0, boxes: box_start..l.boxes.len(), runs: run_start..l.runs.len(),
                    shapes: 0..0, texts: 0..0,
                });
                return;
            }
            if dom.tag(node) == Some("iframe") {
                let run_start = l.runs.len();
                let (w, h) = iframe_size(dom, node);
                let idx = make_iframe_box(l, dom, node, &style, 0.0, 0.0, w, h);
                items.push(InlineItem::Block {
                    box_idx: idx, style: style.clone(), width: w, height: h,
                    x: 0.0, y: 0.0, off_y: 0.0,
                    boxes: idx + 1..l.boxes.len(), runs: run_start..l.runs.len(),
                    shapes: 0..0, texts: 0..0,
                });
                return;
            }
            if style.display == Display::None { return; }
            if is_control(dom.tag(node)) {
                let (w, h) = control_size(dom, sheets, node, &style, available);
                let (control_idx, runs) = make_control_box(l, dom, sheets, node, &style, 0.0, 0.0, w, h);
                items.push(InlineItem::Block {
                    box_idx: control_idx, style: style.clone(), width: w, height: h,
                    x: 0.0, y: 0.0, off_y: 0.0, boxes: control_idx + 1..l.boxes.len(), runs,
                    shapes: 0..0, texts: 0..0,
                });
                return;
            }
            if style.display == Display::Inline && dom.tag(node) != Some("img") {
                if let Some(decls) = pseudo_rule(dom, sheets, node, "before") {
                    if let Some(text) = pseudo_content(dom, node, &decls, &counter_snapshot) {
                        items.push(InlineItem::Text {
                            node, text, style: pseudo_style(&style, &decls),
                        });
                    }
                }
                let children = dom.children(node);
                if depth >= ctx_options().max_depth {
                    let flat = collapse_ws(&dom.text_content(node));
                    if !flat.is_empty() {
                        items.push(InlineItem::Text { node, text: flat, style: style.clone() });
                    }
                } else {
                    for child in children {
                        collect_inline(l, dom, sheets, child, &style, items, available, node, depth + 1);
                    }
                }
                if let Some(decls) = pseudo_rule(dom, sheets, node, "after") {
                    if let Some(text) = pseudo_content(dom, node, &decls, &counter_snapshot) {
                        items.push(InlineItem::Text {
                            node, text, style: pseudo_style(&style, &decls),
                        });
                    }
                }
                return;
            }
            if dom.tag(node) == Some("img") {
                l.image_hints.push(ImageHint {
                    node,
                    rendering: declared_string(dom, sheets, node, "image-rendering")
                        .unwrap_or_default(),
                    position: declared_string(dom, sheets, node, "object-position").unwrap_or_default(),
                });
            }
            let (w, h) = atomic_size(dom, sheets, node, &style, available);
            if dom.tag(node) == Some("img") {
                if let Some(srcset) = dom.attr(node, "srcset") {
                    let candidates = parse_image_candidates(srcset);
                    let chosen = choose_source(&candidates, l.width);
                    l.image_sources.push(ImageSourceRequest {
                        node, x: 0.0, y: 0.0, width: w, height: h,
                        candidates, chosen,
                    });
                }
            }
            let mut image_off_y = 0.0f32;
            if dom.tag(node) == Some("img")
                && declared_string(dom, sheets, node, "object-fit").as_deref() == Some("contain") {
                let slot = declared_len(dom, sheets, node, "height", style.font_size)
                    .or(style.height)
                    .or_else(|| dom.attr(node, "height").and_then(|v| v.parse().ok()))
                    .unwrap_or(90.0);
                let pos = declared_string(dom, sheets, node, "object-position").unwrap_or_default();
                let factor = match pos.as_str() {
                    "top" => 0.0,
                    "bottom" => 1.0,
                    p => p.strip_suffix('%').and_then(|v| v.parse::<f32>().ok())
                        .map(|n| (n / 100.0).clamp(0.0, 1.0))
                        .unwrap_or(0.5),
                };
                image_off_y = (slot - h) * factor;
            }
            let idx = l.push_box(Box {
                node: Some(node), x: 0.0, y: 0.0, width: w, height: h,
                style: style.clone(), children: Vec::new(), runs: Vec::new(), z_index: 0,
            });
            let run_start = l.runs.len();
            let box_start = l.boxes.len();
            if dom.tag(node) != Some("img") {
                let (child_h, _) = layout_children(l, dom, sheets, node, 0.0, 0.0, w, idx, None, depth);
                let inner = child_h + style.padding.vertical() + style.border_width.vertical();
                l.boxes[idx].height = h.max(inner);
            }
            items.push(InlineItem::Block {
                box_idx: idx, style: style.clone(), width: w,
                height: l.boxes[idx].height, x: 0.0, y: 0.0, off_y: image_off_y,
                boxes: box_start..l.boxes.len(), runs: run_start..l.runs.len(),
                shapes: 0..0, texts: 0..0,
            });
        }
        _ => {}
    }
}

fn atomic_size(dom: &Dom, sheets: &[Stylesheet], node: NodeId, style: &ComputedStyle, available: f32) -> (f32, f32) {
    let attr_dim = |name: &str| dom.attr(node, name).and_then(|v| v.parse::<f32>().ok());
    let percent = |value: Option<&str>, base: f32| -> Option<f32> {
        let value = value?;
        let n = value.strip_suffix('%')?.parse::<f32>().ok()?;
        Some(n.clamp(0.0, 100.0) / 100.0 * base)
    };
    let declared_w = declared_len(dom, sheets, node, "width", style.font_size);
    let css_width = declarations(dom, sheets, node).into_iter().rev()
        .find(|(k, _)| k == "width").map(|(_, v)| v);
    if dom.tag(node) == Some("img") {
        let fit = declared_string(dom, sheets, node, "object-fit").unwrap_or_default();
        if matches!(fit.as_str(), "contain" | "cover" | "scale-down") {
            let iw = attr_dim("width").unwrap_or(120.0);
            let ih = attr_dim("height").unwrap_or(90.0);
            let tw = declared_w.or(style.width).or(attr_dim("width")).unwrap_or(iw);
            let th = declared_len(dom, sheets, node, "height", style.font_size)
                .or(style.height).or(attr_dim("height")).unwrap_or(ih);
            let scale = match fit.as_str() {
                "cover" => (tw / iw).max(th / ih),
                "scale-down" => (tw / iw).min(th / ih).min(1.0),
                _ => (tw / iw).min(th / ih),
            };
            return ((iw * scale).max(1.0), (ih * scale).max(1.0));
        }
    }
    let w = percent(dom.attr(node, "width"), available)
        .or_else(|| percent(css_width.as_deref(), available))
        .or(declared_w)
        .or(style.width)
        .or_else(|| attr_dim("width"))
        .unwrap_or_else(|| measure_styled(&dom.text_content(node), style.font_size, style.font_weight >= 600)
            + style.padding.horizontal());
    let css_height = declared_string(dom, sheets, node, "height")
        .and_then(|v| v.strip_suffix('%').and_then(|p| p.parse::<f32>().ok())
            .map(|n| n.clamp(0.0, 100.0) / 100.0 * available));
    let h = css_height
        .or_else(|| declared_len(dom, sheets, node, "height", style.font_size))
        .or(style.height)
        .or_else(|| attr_dim("height"))
        .or_else(|| aspect_height(dom, sheets, node, w))
        .unwrap_or_else(|| line_height(style) + style.padding.vertical());
    let w = if dom.tag(node) == Some("img") { w } else {
        let need = measure_styled(&dom.text_content(node), style.font_size, style.font_weight >= 600)
            + style.padding.horizontal() + style.border_width.horizontal();
        w.max(need).min(available.max(1.0))
    };
    (w.max(1.0), h.max(1.0))
}

fn wrap_inline(items: &[InlineItem], max_width: f32, break_all: bool, hyphens: bool, balance: bool) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    let mut current: Vec<LineItem> = Vec::new();
    let mut width: f32 = 0.0;
    let mut height: f32 = 0.0;
    let max_width = max_width.max(1.0);

    fn finish(lines: &mut Vec<Line>, current: &mut Vec<LineItem>, width: &mut f32, height: &mut f32) {
        lines.push(Line { items: std::mem::take(current), width: *width, height: (*height).max(1.0) });
        *width = 0.0;
        *height = 0.0;
    }

    fn push_token(
        lines: &mut Vec<Line>, current: &mut Vec<LineItem>, width: &mut f32, height: &mut f32,
        source: &str, start: usize, end: usize, item_idx: usize,
        fs: f32, bold: bool, lh: f32, max_width: f32, hyphens: bool,
    ) {
        let tok = &source[start..end];
        let w = measure_styled(tok, fs, bold);
        let space = tok.trim().is_empty();
        if space && current.is_empty() { return; }
        if *width + w > max_width && !current.is_empty() {
            finish(lines, current, width, height);
            if space { return; }
        }
        if w <= max_width {
            *width += w;
            *height = (*height).max(lh);
            current.push(LineItem { item_idx, text: None, range: Some((start, end)), x_offset: 0.0, advance: w });
            return;
        }
        let mut chunk = String::new();
        for ch in tok.chars() {
            chunk.push(ch);
            let cw = measure_styled(&chunk, fs, bold);
            if *width + cw <= max_width || chunk.len() <= 1 { continue; }
            let available_here = (max_width - *width).max(1.0);
            let natural = chunk.char_indices().rev()
                .filter(|(i, c)| *i > 0 && matches!(c, '/' | '-' | '.' | '_' | '?' | '=' | '&'))
                .map(|(i, c)| i + c.len_utf8())
                .find(|&at| measure_styled(&chunk[..at], fs, bold) <= available_here);
            let split_at = natural.or_else(|| {
                let mut boundary = None;
                for (i, _) in chunk.char_indices().skip(1) {
                    if measure_styled(&chunk[..i], fs, bold) <= available_here {
                        boundary = Some(i);
                    } else { break; }
                }
                boundary
            }).unwrap_or(chunk.len());
            if split_at >= chunk.len() { continue; }
            let mut first = chunk[..split_at].to_string();
            if natural.is_none() && hyphens && !first.ends_with('-') { first.push('-'); }
            let rest = chunk[split_at..].to_string();
            let pw = measure_styled(&first, fs, bold);
            current.push(LineItem { item_idx, text: Some(first), range: None, x_offset: 0.0, advance: pw });
            *height = (*height).max(lh);
            finish(lines, current, width, height);
            chunk = rest;
        }
        if !chunk.is_empty() {
            let cw = measure_styled(&chunk, fs, bold);
            *width += cw;
            *height = (*height).max(lh);
            current.push(LineItem { item_idx, text: Some(chunk), range: None, x_offset: 0.0, advance: cw });
            }
    }

    for (item_idx, item) in items.iter().enumerate() {
        match item {
            InlineItem::Break => finish(&mut lines, &mut current, &mut width, &mut height),
            InlineItem::Text { text, style, .. } => {
                let fs = style.font_size;
                let bold = style.font_weight >= 600;
                let lh = line_height(style);
                let bytes = text.as_bytes();
                let mut word_start = 0usize;
                for pos in 0..=bytes.len() {
                    if pos != bytes.len() && bytes[pos] != b' ' { continue; }
                    let word = &text[word_start..pos];
                    if !word.is_empty() {
                        if break_all {
                            for (i, _) in word.char_indices() {
                                let end = word[i..].chars().next().map(|c| i + c.len_utf8()).unwrap_or(word.len());
                                push_token(&mut lines, &mut current, &mut width, &mut height, text, word_start + i, word_start + end, item_idx, fs, bold, lh, max_width, hyphens);
                            }
                        } else {
                            push_token(&mut lines, &mut current, &mut width, &mut height, text, word_start, pos, item_idx, fs, bold, lh, max_width, hyphens);
                        }
                    }
                    if pos < bytes.len() { push_token(&mut lines, &mut current, &mut width, &mut height, text, pos, pos + 1, item_idx, fs, bold, lh, max_width, hyphens); }
                    word_start = pos + 1;
                }
            }
            InlineItem::Block { style, width: w, height: h, .. } => {
                let advance = w + style.margin.horizontal();
                if width + advance > max_width && !current.is_empty() {
                    finish(&mut lines, &mut current, &mut width, &mut height);
                }
                width += advance;
                height = height.max(*h + style.margin.vertical());
                current.push(LineItem { item_idx, text: None, range: None, x_offset: style.margin.left, advance });
            }
        }
    }
    if !current.is_empty() { finish(&mut lines, &mut current, &mut width, &mut height); }
    if balance && lines.len() > 1 {
        for _ in 0..4 {
            let mut longest = 0usize;
            let mut shortest = 0usize;
            for i in 1..lines.len() {
                if lines[i].width > lines[longest].width { longest = i; }
                if lines[i].width < lines[shortest].width { shortest = i; }
            }
            if longest == shortest || lines[longest].items.len() <= 1
                || lines[longest].width <= lines[shortest].width * 1.2 { break; }
            let Some(item) = lines[longest].items.last().cloned() else { break; };
            if lines[shortest].width + item.advance > max_width { break; }
            lines[longest].items.pop();
            lines[longest].width -= item.advance;
            lines[shortest].items.insert(0, item);
            lines[shortest].width += lines[shortest].items[0].advance;
        }
    }
    lines
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
        } else {
            if space { out.push(' '); space = false; }
            out.push(c);
        }
    }
    if space { out.push(' '); }
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    fn run_texts(l: &Layout) -> Vec<&str> { l.runs.iter().map(|r| r.text.as_str()).collect() }

    #[test]
    fn large_dom_layout_is_fast() {
        let mut html = String::from("<html><head><style>.row{padding:4px;color:#333}.row b{font-weight:700}</style></head><body>");
        for i in 0..1200 {
            html.push_str(&format!(
                "<div class='row'><b>item {i}</b><span> some text {i} with words</span></div>"
            ));
        }
        html.push_str("</body></html>");
        let dom = ferrum_html::parse(&html);
        let start = std::time::Instant::now();
        let l = layout(&dom, &[], 1200.0);
        let elapsed = start.elapsed();
        eprintln!("LAYOUT1200 {elapsed:?}");
        assert!(l.boxes.len() >= 1200, "large DOM lost boxes");
        if !cfg!(debug_assertions) {
            assert!(elapsed.as_secs_f64() < 1.0, "layout too slow: {elapsed:?}");
        }
    }

    #[test]
    fn boxes_and_text() {
        let dom = ferrum_html::parse("<html><body><div style='width:100px;background:#eee'>hello world this is a long line</div><p>second</p></body></html>");
        let sheets = vec![];
        let l = layout(&dom, &sheets, 200.0);
        assert!(l.boxes.len() >= 3);
        assert!(l.runs.len() > 1);
        assert!(l.runs.iter().any(|r| r.text.contains("second")));
        assert!(l.height > 16.0);
    }

    #[test]
    fn cyrillic_measure_uses_renderer_metrics() {
        let w = measure("Привет мир — batya@server", 16.0);
        assert!(w > 100.0, "implausibly narrow: {w}");
        assert_eq!(w, ferrum_render::measure_text("Привет мир — batya@server", 16.0, false));
        assert!(measure("Ш", 16.0) > measure("I", 16.0));
    }

    #[test]
    fn cyrillic_text_wraps_inside_box() {
        let dom = ferrum_html::parse(
            "<html><body><div style='width:100px'>Привет мир, это длинный русский текст для переноса</div></body></html>",
        );
        let l = layout(&dom, &[], 240.0);
        assert!(l.runs.len() > 2, "expected several wrapped lines");
        assert!(l.runs.iter().any(|r| r.text.contains("Привет")));
        for run in &l.runs {
            assert!(run.width <= 101.0, "run overflows its 100px box: {:?}", run);
        }
    }

    #[test]
    fn long_word_is_broken() {
        let items = vec![(0usize, "Оченьдлинноенеразрывноеслово".into(),
            ferrum_css::ComputedStyle { font_size: 16.0, ..Default::default() })];
        let text_items: Vec<InlineItem> = items.into_iter()
            .map(|(node, text, style)| InlineItem::Text { node: ferrum_html::NodeId::from(node), text, style })
            .collect();
        let lines = wrap_inline(&text_items, 40.0, false, false, false);
        assert!(lines.len() > 1);
        assert!(lines.iter().flat_map(|l| &l.items).all(|li| li.advance <= 41.0));
    }

    #[test]
    fn inline_image_and_span_share_a_line() {
        let dom = ferrum_html::parse(
            "<html><body><div style='width:320px'>Слева <img width='40' height='30' src='x.png'> справа <span>ещё текст</span></div></body></html>",
        );
        let l = layout(&dom, &[], 340.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains("Слева")));
        assert!(texts.iter().any(|t| t.contains("справа")));
        assert!(texts.iter().any(|t| t.contains("ещё")) && texts.iter().any(|t| t.contains("текст")));
        let img = l.boxes.iter().find(|b| b.node.and_then(|n| dom.tag(n)) == Some("img"))
            .expect("image box");
        assert_eq!((img.width, img.height), (40.0, 30.0));
        let left = l.runs.iter().find(|r| r.text.contains("Слева")).unwrap();
        let right = l.runs.iter().find(|r| r.text.contains("справа")).unwrap();
        assert!(left.x < img.x && img.x < right.x, "inline order broken");
        assert!((left.y - right.y).abs() < 8.0, "text runs should share a baseline");
    }

    #[test]
    fn inline_images_wrap_by_width() {
        let dom = ferrum_html::parse(
            "<html><body><div style='width:120px'><img width='50' height='40' src='a'><img width='50' height='40' src='b'><img width='50' height='40' src='c'></div></body></html>",
        );
        let l = layout(&dom, &[], 160.0);
        let imgs: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img")))
            .collect();
        assert_eq!(imgs.len(), 3);
        assert!(imgs[0].y == imgs[1].y, "first two images should share a line");
        assert!(imgs[2].y > imgs[1].y, "third image should wrap");
    }

    #[test]
    fn percentage_width_inline_image() {
        let dom = ferrum_html::parse(
            "<html><body><div style='width:200px'><img style='width:50%;height:40px' src='a'></div></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        let img = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img"))).unwrap();
        assert_eq!(img.width, 100.0, "50% of 200px container");
    }

    #[test]
    fn br_breaks_inline_line() {
        let dom = ferrum_html::parse(
            "<html><body><div>первая строка<br>вторая строка</div></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let first = l.runs.iter().find(|r| r.text.contains("первая")).unwrap();
        let second = l.runs.iter().find(|r| r.text.contains("вторая")).unwrap();
        assert!(second.y > first.y + 10.0, "br did not advance the line");
        assert!(second.x <= first.x + 1.0);
    }

    #[test]
    fn text_align_center_and_right() {
        let dom = ferrum_html::parse(
            "<html><body><div style='width:300px;text-align:center'>центр</div><div style='width:300px;text-align:right'>вправо</div><div style='width:300px'>влево</div></body></html>",
        );
        let l = layout(&dom, &[], 320.0);
        let center = l.runs.iter().find(|r| r.text.trim() == "центр").unwrap();
        let right = l.runs.iter().find(|r| r.text.trim() == "вправо").unwrap();
        let left = l.runs.iter().find(|r| r.text.trim() == "влево").unwrap();
        assert!(center.x > left.x + 40.0, "center alignment ignored");
        assert!(right.x > center.x + 40.0, "right alignment ignored");
        assert!(right.x + right.width <= 320.0);
    }

    #[test]
    fn lists_have_markers_and_indent() {
        let dom = ferrum_html::parse(
            "<html><body><ul><li>первый пункт</li><li>второй пункт</li></ul><ol><li>один</li><li>два</li></ol></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains("•")), "bullet marker missing: {texts:?}");
        assert!(texts.iter().any(|t| t.trim_start().starts_with("1.")), "ordered marker missing");
        assert!(texts.iter().any(|t| t.trim_start().starts_with("2.")), "ordered numbering missing");
        let first = l.runs.iter().find(|r| r.text.contains("первый")).unwrap();
        assert!(first.x > 20.0, "list items should be indented");
    }

    #[test]
    fn line_height_beats_font_size() {
        let style = ComputedStyle { font_size: 16.0, ..Default::default() };
        assert!(line_height(&style) > 16.0);
        let dom = ferrum_html::parse("<html><body><div>одна строка</div><div>вторая строка</div></body></html>");
        let l = layout(&dom, &[], 400.0);
        let a = l.runs.iter().find(|r| r.text.contains("одна")).unwrap();
        let b = l.runs.iter().find(|r| r.text.contains("вторая")).unwrap();
        assert!(b.y - a.y >= 18.0, "vertical rhythm too tight");
    }

    #[test]
    fn auto_margins_center_a_block() {
        let sheets = vec![ferrum_css::parse("body{max-width:200px;margin:auto}")];
        let dom = ferrum_html::parse("<html><body><p>центр</p></body></html>");
        let l = layout(&dom, &sheets, 600.0);
        let body = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("body"))).unwrap();
        assert_eq!(body.width, 200.0);
        assert!(body.x > 190.0 && body.x < 210.0, "body not centred: x={}", body.x);
        let run = l.runs.iter().find(|r| r.text.contains("центр")).unwrap();
        assert!(run.x > 190.0, "text did not follow the centred box");
    }

    #[test]
    fn body_padding_top_moves_content_down() {
        let sheets = vec![ferrum_css::parse("body{padding:120px 20px 0}")];
        let dom = ferrum_html::parse("<html><body><p>ниже</p></body></html>");
        let l = layout(&dom, &sheets, 400.0);
        let run = l.runs.iter().find(|r| r.text.contains("ниже")).unwrap();
        assert!(run.y > 120.0, "padding-top ignored: y={}", run.y);
        let body = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("body"))).unwrap();
        assert!(body.height > 120.0, "padding is missing from the box height");
    }

    #[test]
    fn example_domain_centers_column_and_pushes_it_down() {
        let sheets = vec![ferrum_css::parse(
            "body{font:16px/1.6 system-ui,sans-serif;max-width:26em;margin:auto;padding:25vh 2em 2em;text-align:center}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><p>This domain is for use in documentation examples without needing permission.</p></body></html>",
        );
        let l = layout(&dom, &sheets, 1024.0);
        let body = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("body"))).unwrap();
        assert_eq!(body.width, 416.0, "26em should be 416px");
        assert!(body.x > 290.0 && body.x < 320.0, "body not centred: {}", body.x);
        let run = l.runs.iter().find(|r| r.text.contains("domain")).unwrap();
        assert!(run.y > 170.0, "25vh padding-top ignored: {}", run.y);
        assert!(run.x > 320.0, "text not inside centred column: {}", run.x);
        assert!(run.x + run.width < 730.0);
    }

    #[test]
    fn font_shorthand_sets_size_and_line_height() {
        let sheets = vec![ferrum_css::parse("body{font:16px/1.6 sans-serif}")];
        let dom = ferrum_html::parse("<html><body><p>строчка</p></body></html>");
        let body = dom.nodes.iter().enumerate()
            .find(|(_, n)| matches!(&n.kind, ferrum_html::NodeKind::Element { tag, .. } if tag.as_str() == "body"))
            .map(|(i, _)| ferrum_html::NodeId::from(i)).unwrap();
        let computed = ferrum_css::compute(&dom, body, &sheets, None);
        assert_eq!(computed.font_size, 16.0);
        assert!((computed.line_height - 25.6).abs() < 0.5, "leading: {}", computed.line_height);
        assert!(computed.font_family.contains("sans-serif"));
    }

    #[test]
    fn flex_row_space_between_and_gap() {
        let sheets = vec![ferrum_css::parse(
            ".row{display:flex;justify-content:space-between;gap:10px}.row div{width:40px;height:20px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='row'><div>один</div><div>два</div><div>три</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 500.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 3);
        assert!(items[0].x < items[1].x && items[1].x < items[2].x);
        assert!(items[1].x - items[0].x > 40.0, "gap/space-between ignored");
        assert!(items[2].x + items[2].width <= 1000.0);
        assert!(items.iter().all(|b| b.y == items[0].y), "row items share a baseline");
        let row = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("row"))).unwrap();
        assert!(row.height < 80.0, "row height must not include its main-axis width: {}", row.height);
    }

    #[test]
    fn flex_column_align_center_and_flex_end() {
        let sheets = vec![ferrum_css::parse(
            ".col{display:flex;flex-direction:column;align-items:center;gap:8px}\
             .col div{height:18px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='col'><div style='width:40px'>a</div><div style='width:80px'>b</div><div style='width:20px'>c</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 3);
        assert!(items[0].y < items[1].y && items[1].y < items[2].y);
        for item in &items {
            let expected = 8.0 + (300.0 - item.width) * 0.5;
            assert!((item.x - expected).abs() < 1.0, "align-items:center failed: {} vs {}", item.x, expected);
        }
        let col = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("col"))).unwrap();
        assert!((col.height - 70.0).abs() < 12.0, "column height unexpected: {}", col.height);
    }

    #[test]
    fn flex_row_flex_end() {
        let sheets = vec![ferrum_css::parse(
            ".row{display:flex;justify-content:flex-end}.row div{width:30px;height:20px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='row'><div>a</div><div>b</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 208.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 2);
        assert!(items[1].x + items[1].width > items[0].x + 50.0);
        assert!(items[1].x + items[1].width <= 216.1);
    }

    #[test]
    fn form_controls_render_value_placeholder_and_checkbox() {
        let dom = ferrum_html::parse(
            "<html><body><input placeholder='Логин'><input value='batya'>\
             <button>Войти</button><textarea>Привет\nмир</textarea>\
             <input type='checkbox' checked></body></html>",
        );
        let l = layout(&dom, &[], 700.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains("Логин")), "placeholder missing: {texts:?}");
        assert!(texts.iter().any(|t| t.contains("batya")));
        assert!(texts.iter().any(|t| t.contains("Войти")));
        assert!(texts.iter().any(|t| t.contains("Привет")));
        assert!(texts.iter().any(|t| t.contains("мир")));
        assert!(texts.iter().any(|t| t.contains("✓")), "checkbox mark missing");
        let controls: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| is_control(dom.tag(n))))
            .collect();
        assert_eq!(controls.len(), 5);
        assert!(controls.iter().all(|b| (b.style.background >> 24) != 0 && b.style.border_width.top > 0.0));
        let checkbox = controls.iter().find(|b| dom.attr(b.node.unwrap(), "type") == Some("checkbox")).unwrap();
        assert_eq!((checkbox.width, checkbox.height), (16.0, 16.0));
    }

    #[test]
    fn table_rows_columns_and_headers() {
        let dom = ferrum_html::parse(
            "<html><body><table style='width:400px;border-collapse:collapse'>\
             <thead><tr><th>Имя</th><th>Возраст</th></tr></thead>\
             <tbody><tr><td>batya</td><td>42</td></tr><tr><td>spinach</td><td>3</td></tr></tbody></table></body></html>",
        );
        let l = layout(&dom, &[], 500.0);
        let cells: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| matches!(dom.tag(n), Some("th" | "td"))))
            .collect();
        assert_eq!(cells.len(), 6, "expected six table cells");
        assert!(cells[0].style.font_weight >= 700, "th should be bold");
        assert!(cells[0].y == cells[1].y, "cells in a row must share y");
        assert!(cells[2].x == cells[4].x && cells[3].x == cells[5].x, "columns must align");
        assert!(cells[2].y > cells[0].y, "rows must stack");
        assert!(l.runs.iter().any(|r| r.text.contains("Имя")));
        assert!(l.runs.iter().any(|r| r.text.contains("spinach")));
        assert!(l.boxes.iter().any(|b| b.node.is_none() && b.height <= 1.0 && b.width > 300.0),
            "collapsed borders should add separators");
    }

    #[test]
    fn text_transform_uppercase_and_capitalize() {
        let sheets = vec![ferrum_css::parse(".up{text-transform:uppercase}.cap{text-transform:capitalize}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='up'>привет мир</div><div class='cap'>привет мир</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| *t == "ПРИВЕТ"), "uppercase failed: {texts:?}");
        assert!(texts.iter().any(|t| *t == "Привет"), "capitalize failed: {texts:?}");
    }

    #[test]
    fn overflow_hidden_clips_descendants() {
        let sheets = vec![ferrum_css::parse(".clip{width:100px;height:40px;overflow:hidden}")];
        let dom = ferrum_html::parse(
            "<html><body><h1>заголовок вне клипа</h1><div class='clip'><div style='width:300px;height:120px;background:#ff0000'>очень длинный текст который должен обрезаться</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let inner = l.boxes.iter().find(|b| b.style.background == 0xffff_0000).unwrap();
        assert!(inner.width <= 100.0 && inner.height <= 40.0,
            "child escaped the clip rect: {}x{}", inner.width, inner.height);
        assert!(l.runs.iter().filter(|r| r.text.contains("длинный")).all(|r| r.width <= 100.0));
        assert!(l.runs.iter().any(|r| r.text.contains("заголовок")), "runs outside the clip must survive");
    }

    #[test]
    fn object_fit_keeps_aspect_ratio() {
        let dom = ferrum_html::parse(
            "<html><body><img width='200' height='100' style='width:100px;height:100px;object-fit:contain'>\
             <img width='200' height='100' style='width:100px;height:100px;object-fit:cover'></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let imgs: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img"))).collect();
        assert_eq!(imgs.len(), 2);
        assert!((imgs[0].width - 100.0).abs() < 0.1 && (imgs[0].height - 50.0).abs() < 0.1,
            "contain should be 100x50: {:?}", (imgs[0].width, imgs[0].height));
        assert!(imgs[1].width > imgs[0].width && imgs[1].height >= 40.0,
            "cover should fill the slot (and be clipped by the parent): {:?}", (imgs[1].width, imgs[1].height));
    }

    #[test]
    fn filters_and_backdrop_are_recorded() {
        let sheets = vec![ferrum_css::parse(
            ".fx{width:100px;height:40px;filter:grayscale(80%);backdrop-filter:blur(4px)}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='fx'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.filters.len(), 1);
        assert_eq!(l.filters[0].kind, "grayscale");
        assert!((l.filters[0].amount - 80.0).abs() < 0.1);
        assert!(l.boxes.iter().any(|b| b.node.is_none()
            && (b.style.background >> 24) > 0x18 && (b.style.background >> 24) < 0x50));
    }

    #[test]
    fn css_transform_moves_boxes_and_records_matrix() {
        let dom = ferrum_html::parse(
            "<html><body><div style='width:100px;height:40px;transform:translate(30px,20px) rotate(10deg)'>повёрнут</div></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        assert_eq!(l.transforms.len(), 1);
        let b = l.boxes.iter().find(|b| b.node.is_some_and(|n| {
            dom.attr(n, "style").unwrap_or("").contains("transform")
        })).unwrap();
        assert!(b.x > 30.0 && b.y > 12.0, "transform did not move the box: {} {}", b.x, b.y);
        assert!((l.transforms[0].matrix.a - 0.9848).abs() < 0.02);
    }

    #[test]
    fn svg_text_and_group_transform() {
        let dom = ferrum_html::parse(
            "<html><body><svg width='200' height='200' viewBox='0 0 100 100'>\
             <text x='10' y='20' font-size='12' fill='#ff0000'>Привет</text>\
             <g transform='translate(20,10) scale(2)'><rect x='5' y='5' width='10' height='10' fill='#00ff00'/></g>\
             </svg></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        assert!(l.svg_texts.iter().any(|t| t.text == "Привет"));
        assert!(l.runs.iter().any(|r| r.text == "Привет" && r.style.color == 0xffff_0000));
        let rect = l.svg_shapes.iter().find(|s| matches!(s.primitive, SvgPrimitive::Rect { .. })).unwrap();
        assert!((rect.scale_x - 4.0).abs() < 0.01, "group scale should multiply: {}", rect.scale_x);
    }

    #[test]
    fn background_size_and_position_are_exposed() {
        let sheets = vec![ferrum_css::parse(
            ".bg{width:100px;height:40px;background-image:url('x.png');background-size:cover;background-position:center}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='bg'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.background_images.len(), 1);
        assert_eq!(l.background_images[0].size, "cover");
        assert_eq!(l.background_images[0].position, "center");
    }

    #[test]
    fn outline_and_inset_shadow_decorations() {
        let sheets = vec![ferrum_css::parse(
            ".card{width:100px;height:40px;outline:2px solid #ff0000;box-shadow:inset 0 3px 6px #000000}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='card'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert!(l.boxes.iter().any(|b| b.node.is_none() && b.style.background == 0xffff_0000
            && b.width <= 2.1), "outline missing");
        let insets = l.boxes.iter().filter(|b| b.node.is_none()
            && (b.style.background >> 24) > 0 && (b.style.background >> 24) < 60).count();
        assert!(insets >= 6, "inset shadow layers missing: {insets}");
    }

    #[test]
    fn direction_rtl_right_aligns_text() {
        let sheets = vec![ferrum_css::parse("div{direction:rtl;width:200px}")];
        let dom = ferrum_html::parse("<html><body><div>привет</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let run = l.runs.iter().find(|r| r.text.contains("привет")).unwrap();
        assert!(run.x > 100.0, "rtl text should align right: {}", run.x);
    }

    #[test]
    fn table_border_spacing_adds_gaps() {
        let sheets = vec![ferrum_css::parse("table{border-spacing:8px}")];
        let dom = ferrum_html::parse(
            "<html><body><table><tr><td style='width:50px'>a</td><td style='width:50px'>b</td></tr></table></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let cells: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("td"))).collect();
        assert_eq!(cells.len(), 2);
        assert!(cells[1].x - cells[0].x - cells[0].width >= 7.0,
            "border-spacing missing: {} {} {}", cells[0].x, cells[0].width, cells[1].x);
    }

    #[test]
    fn white_space_pre_line_preserves_newlines_only() {
        let sheets = vec![ferrum_css::parse(".p{white-space:pre-line}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='p'>первая   строка\nвторая</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let runs: Vec<&Run> = l.runs.iter().filter(|r| !r.text.is_empty()).collect();
        let joined: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert!(joined.contains("первая строка"), "spaces should collapse in pre-line: {:?}", joined);
        assert!(runs.iter().any(|r| r.text.contains("вторая") && r.y > 25.0));
    }

    #[test]
    fn text_wrap_balance_redistributes_words() {
        let sheets = vec![ferrum_css::parse(".b{width:90px;text-wrap:balance}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='b'>очень длинный текст который переносится на несколько строк</div></body></html>",
        );
        let l = layout(&dom, &sheets, 200.0);
        let runs: Vec<&Run> = l.runs.iter().filter(|r| !r.text.trim().is_empty()).collect();
        assert!(runs.len() > 2, "text should wrap");
        let widths: Vec<f32> = {
            let mut map: Vec<(f32, f32)> = Vec::new();
            for r in &runs {
                if let Some(entry) = map.iter_mut().find(|(y, _)| (*y - r.y).abs() < 1.0) { entry.1 += r.width; }
                else { map.push((r.y, r.width)); }
            }
            map.into_iter().map(|(_, w)| w).collect()
        };
        assert!(widths.len() > 1);
        let max = widths.iter().fold(0.0f32, |a, w| a.max(*w));
        let min = widths.iter().fold(f32::MAX, |a, w| a.min(*w));
        assert!(max / min.max(1.0) < 2.5, "balanced lines too uneven: {:?}", widths);
    }

    #[test]
    fn harmless_text_properties_do_not_break_layout() {
        let sheets = vec![ferrum_css::parse(
            ".x{text-justify:inter-word;font-variant-numeric:tabular-nums}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='x'>1234 текст</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert!(l.runs.iter().any(|r| r.text.contains("1234")));
    }

    #[test]
    fn select_optgroup_textarea_rows_and_password() {
        let dom = ferrum_html::parse(
            "<html><body><select><optgroup label='A'><option>Alpha</option></optgroup>\
             <optgroup label='B'><option selected>Beta</option></optgroup></select>\
             <textarea rows='4' cols='10'>текст</textarea>\
             <input type='password' value='secret' placeholder='пароль'></body></html>",
        );
        let l = layout(&dom, &[], 500.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| *t == "Beta"), "selected option inside optgroup missing");
        assert!(!texts.iter().any(|t| *t == "Alpha"));
        assert!(texts.iter().any(|t| t.contains('•')) && !texts.iter().any(|t| t.contains("secret")));
        let textarea = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("textarea"))).unwrap();
        assert!(textarea.height > 70.0 && textarea.width > 50.0, "rows/cols ignored: {:?}", (textarea.width, textarea.height));
    }

    #[test]
    fn object_fit_scale_down_never_upscales() {
        let dom = ferrum_html::parse(
            "<html><body><img width='60' height='45' style='width:200px;height:200px;object-fit:scale-down' src='x'></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let img = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img"))).unwrap();
        assert!((img.width - 60.0).abs() < 1.0 && (img.height - 45.0).abs() < 1.0,
            "scale-down should keep intrinsic size: {:?}", (img.width, img.height));
    }

    #[test]
    fn grid_auto_flow_column_and_template_shorthand() {
        let sheets = vec![ferrum_css::parse(
            ".g{display:grid;grid-template-columns:repeat(2,80px);grid-template-rows:repeat(2,20px);grid-auto-flow:column}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='g'><div>1</div><div>2</div><div>3</div><div>4</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 4);
        assert!(items[1].y > items[0].y && items[1].x == items[0].x, "column flow should fill rows first");
        assert!(items[2].x > items[0].x, "third item should start a new column");
    }

    #[test]
    fn subgrid_inherits_parent_columns() {
        let sheets = vec![ferrum_css::parse(
            ".g{display:grid;grid-template-columns:repeat(2,100px)}\
             .sub{grid-column:1/-1;grid-template-columns:subgrid}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='g'><div class='sub'><div>A</div><div>B</div></div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let inner: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div")
                && matches!(dom.text_content(n).trim(), "A" | "B")))
            .collect();
        assert_eq!(inner.len(), 2);
        assert!(inner[0].x != inner[1].x, "subgrid children should use inherited tracks");
    }

    #[test]
    fn grid_template_shorthand_defines_areas() {
        let sheets = vec![ferrum_css::parse(
            ".g{display:grid;grid-template:'a a' 30px 'b b' 30px / 100px 100px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='g'><div style='grid-area:a'>A</div><div style='grid-area:b'>B</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let a = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.text_content(n).trim() == "A")).unwrap();
        let b = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.text_content(n).trim() == "B")).unwrap();
        assert!(b.y > a.y, "shorthand areas should place B below A");
        assert!(a.width > 150.0, "A should span both columns");
    }

    #[test]
    fn text_box_trim_lifts_heading() {
        let sheets = vec![ferrum_css::parse("h1{text-box-trim:trim-both;font-size:32px}")];
        let dom = ferrum_html::parse("<html><body><h1>Заголовок</h1></body></html>");
        let plain = layout(&dom, &[], 400.0);
        let trimmed = layout(&dom, &sheets, 400.0);
        assert!(trimmed.runs[0].y < plain.runs[0].y - 2.0,
            "text-box-trim should reduce leading: {} vs {}", trimmed.runs[0].y, plain.runs[0].y);
    }

    #[test]
    fn image_sources_are_recorded() {
        let sheets = vec![ferrum_css::parse(
            ".bg{width:100px;height:40px;background-image:image-set('a.png' 1x, 'b.png' 2x)}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='bg'>x</div><img src='x.png' srcset='small.png 320w, large.png 800w'></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        assert_eq!(l.image_sources.len(), 2);
        assert!(l.image_sources.iter().any(|s| s.candidates.len() == 2
            && s.candidates.iter().any(|(u, _)| u == "a.png")));
        assert!(l.image_sources.iter().any(|s| s.chosen == "large.png"));
    }

    #[test]
    fn grid_template_areas_place_items() {
        let sheets = vec![ferrum_css::parse(
            ".g{display:grid;grid-template-columns:repeat(3,60px);gap:4px;\
             grid-template-areas:'head head head' 'side main main'}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='g'>\
             <div style='grid-area:head'>H</div><div style='grid-area:side'>S</div>\
             <div style='grid-area:main'>M</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let by_text = |text: &str| -> &Box {
            l.boxes.iter().find(|b| b.node.is_some_and(|n| {
                dom.tag(n) == Some("div") && dom.text_content(n).trim() == text
            })).unwrap()
        };
        let head = by_text("H");
        let side = by_text("S");
        let main = by_text("M");
        assert!((head.width - 188.0).abs() < 2.0, "head should span 3 columns: {}", head.width);
        assert!(side.y > head.y && side.y == main.y, "side/main share the second row");
        assert!(main.x > side.x, "main should start in column 2");
    }

    #[test]
    fn grid_justify_items_and_auto_rows() {
        let sheets = vec![ferrum_css::parse(
            ".g{display:grid;grid-template-columns:repeat(2,100px);grid-auto-rows:30px;justify-items:end}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='g'><div style='width:40px'>a</div><div style='width:40px'>b</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "style").is_some()))
            .collect();
        assert_eq!(items.len(), 2);
        assert!((items[0].x - 68.0).abs() < 2.0, "justify-items:end failed: {}", items[0].x);
        assert!(items[0].height >= 30.0, "grid-auto-rows ignored");
    }

    #[test]
    fn grid_place_items_centers_cells() {
        let sheets = vec![ferrum_css::parse(
            ".grid{display:grid;grid-template-columns:repeat(2,100px);place-items:center}.grid div{width:40px;height:20px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='grid'><div>a</div><div>b</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 2);
        assert!((items[0].x - 38.0).abs() < 2.0, "place-items should centre inside the 100px cell: {}", items[0].x);
    }

    #[test]
    fn css_counters_in_pseudo_content() {
        let sheets = vec![ferrum_css::parse(
            ".chapter{counter-reset:section}.chapter h2{counter-increment:section}\
             .chapter h2::before{content:counter(section)'.'}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='chapter'><h2>первый</h2><h2>второй</h2></div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.trim_start().starts_with("1.")), "counter 1 missing: {texts:?}");
        assert!(texts.iter().any(|t| t.trim_start().starts_with("2.")), "counter 2 missing: {texts:?}");
    }

    #[test]
    fn marker_pseudo_element_overrides_bullet() {
        let sheets = vec![ferrum_css::parse("li::marker{content:'→ '}")];
        let dom = ferrum_html::parse("<html><body><ul><li>пункт</li></ul></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains('→')), "custom marker missing: {texts:?}");
        assert!(!texts.iter().any(|t| t.contains('•')));
    }

    #[test]
    fn vertical_align_sub_and_super_images() {
        let dom = ferrum_html::parse(
            "<html><body><div>до <img width='10' height='10' style='vertical-align:sub' src='a'> \
             и <img width='10' height='10' style='vertical-align:super' src='b'> после</div></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let imgs: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.attr(n, "style").unwrap_or("").contains("vertical-align")))
            .collect();
        assert_eq!(imgs.len(), 2);
        assert!(imgs[0].y > imgs[1].y + 4.0, "sub should sit below super");
    }

    #[test]
    fn table_caption_side_bottom_and_empty_cells() {
        let sheets = vec![ferrum_css::parse(
            "table{caption-side:bottom;empty-cells:hide}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><table><caption>Внизу</caption><tr><td>A</td><td></td></tr></table></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let caption = l.runs.iter().find(|r| r.text.trim() == "Внизу").unwrap();
        let cell = l.runs.iter().find(|r| r.text.trim() == "A").unwrap();
        assert!(caption.y > cell.y, "caption-side:bottom ignored");
        assert_eq!(l.boxes.iter().filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("td"))).count(), 1);
    }

    #[test]
    fn ordered_list_start_and_nested_lists() {
        let dom = ferrum_html::parse(
            "<html><body><ol start='5'><li>пять</li><li>шесть<ul><li>вложенный</li></ul></li></ol></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.trim_start().starts_with("5.")));
        assert!(texts.iter().any(|t| t.trim_start().starts_with("6.")));
        assert!(texts.iter().any(|t| t.contains('•')), "nested list marker missing");
    }

    #[test]
    fn list_style_position_inside_removes_indent() {
        let sheets = vec![ferrum_css::parse("ul{list-style-position:inside}")];
        let dom = ferrum_html::parse("<html><body><ul><li>пункт</li></ul></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let item = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("li"))).unwrap();
        assert_eq!(item.style.padding.left, 0.0, "inside markers must not indent the item");
    }

    #[test]
    fn table_caption_is_centered_above_rows() {
        let dom = ferrum_html::parse(
            "<html><body><table style='width:300px'><caption>Таблица</caption><tr><td>ячейка</td></tr></table></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let caption = l.runs.iter().find(|r| r.text.trim() == "Таблица").unwrap();
        let cell = l.runs.iter().find(|r| r.text.contains("ячейка")).unwrap();
        assert!(caption.y < cell.y, "caption must be above the table body");
        assert!(caption.x > 100.0, "caption should be centred: {}", caption.x);
    }

    #[test]
    fn roman_list_markers() {
        let sheets = vec![ferrum_css::parse("ol{list-style-type:lower-roman}")];
        let dom = ferrum_html::parse(
            "<html><body><ol><li>первый</li><li>второй</li><li>третий</li></ol></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.trim_start().starts_with("i.")));
        assert!(texts.iter().any(|t| t.trim_start().starts_with("ii.")));
        assert!(texts.iter().any(|t| t.trim_start().starts_with("iii.")));
    }

    #[test]
    fn columns_balance_by_height() {
        let sheets = vec![ferrum_css::parse(
            ".cols{column-count:2;column-gap:10px;width:240px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='cols'>\
             <div style='height:100px'>A</div><div style='height:20px'>B</div>\
             <div style='height:20px'>C</div><div style='height:100px'>D</div>\
             </div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "style").is_some()))
            .collect();
        assert_eq!(items.len(), 4);
        let left: Vec<&Box> = items.iter().copied().filter(|b| b.x < 100.0).collect();
        let right: Vec<&Box> = items.iter().copied().filter(|b| b.x >= 100.0).collect();
        assert!(!left.is_empty() && !right.is_empty(), "positions {:?}", items.iter().map(|b| (b.x, b.height)).collect::<Vec<_>>());
        let left_h: f32 = left.iter().map(|b| b.height).sum();
        let right_h: f32 = right.iter().map(|b| b.height).sum();
        assert!((left_h - right_h).abs() < 100.0,
            "columns should be height-balanced: {left_h} vs {right_h} {:?}", items.iter().map(|b| (b.x, b.height)).collect::<Vec<_>>());
    }

    #[test]
    fn columns_layout_images_in_cells() {
        let sheets = vec![ferrum_css::parse(".cols{column-count:2;column-gap:10px}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='cols'><img width='40' height='30' src='a'><img width='40' height='30' src='b'><img width='40' height='30' src='c'></div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let imgs: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img"))).collect();
        assert_eq!(imgs.len(), 3);
        assert!(imgs[0].x < imgs[1].x && imgs[2].y > imgs[0].y,
            "images should fill column cells left-to-right then wrap");
    }

    #[test]
    fn keyframes_become_animation_records() {
        let sheets = vec![ferrum_css::parse(
            "@keyframes fade{from{opacity:0}to{opacity:1}}div{animation:fade 2s}",
        )];
        let dom = ferrum_html::parse("<html><body><div>анимация</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.animations.len(), 1);
        let a = &l.animations[0];
        assert_eq!(a.name, "fade");
        assert_eq!(a.duration, 2.0);
        assert!(a.start.iter().any(|(k, v)| k == "opacity" && v == "0"));
        assert!(a.end.iter().any(|(k, v)| k == "opacity" && v == "1"));
        assert!(!a.is_transition);
    }

    #[test]
    fn anchor_positioning_binds_to_named_element() {
        let sheets = vec![ferrum_css::parse(
            ".anchor{anchor-name:--tip;width:100px;height:30px}\
             .tip{position:absolute;position-anchor:--tip;top:anchor(bottom);left:anchor(right);width:40px;height:20px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='anchor'>A</div><div class='tip'>T</div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        assert!(!l.anchors.is_empty());
        let anchor = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("anchor"))).unwrap();
        let tip = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("tip"))).unwrap();
        assert!((tip.y - (anchor.y + anchor.height)).abs() < 2.0, "top:anchor(bottom) failed");
        assert!((tip.x - (anchor.x + anchor.width)).abs() < 2.0, "left:anchor(right) failed");
    }

    #[test]
    fn svg_foreign_object_record() {
        let dom = ferrum_html::parse(
            "<html><body><svg width='120' height='80' viewBox='0 0 120 80'>\
             <foreignObject x='10' y='10' width='80' height='40'><div xmlns='http://www.w3.org/1999/xhtml'>HTML</div></foreignObject>\
             </svg></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        assert_eq!(l.foreign_objects.len(), 1);
        assert_eq!(l.foreign_objects[0].x, 10.0);
        assert!((l.foreign_objects[0].width - 80.0).abs() < 0.1);
    }

    #[test]
    fn registered_property_initial_value_resolves() {
        let sheets = vec![ferrum_css::parse(
            "@property --brand{syntax:'<color>';inherits:false;initial-value:#ff0000}\
             div{color:var(--brand)}",
        )];
        let dom = ferrum_html::parse("<html><body><div>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.runs[0].style.color, 0xffff_0000);
    }

    #[test]
    fn color_mix_and_display_p3_do_not_break() {
        let sheets = vec![ferrum_css::parse(
            ".a{color:color-mix(in srgb,#ff0000 50%,#0000ff 50%)}\
             .b{color:color(display-p3 1 0 0)}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='a'>a</div><div class='b'>b</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let color = l.runs.iter().find(|r| r.text == "a").unwrap().style.color;
        let rgb = ferrum_render::rgba(color);
        assert!(rgb[0] > 100 && rgb[2] > 100 && rgb[1] < 50, "colour mix: {:?}", rgb);
        assert!(l.runs.iter().any(|r| r.text == "b"));
    }

    #[test]
    fn view_transition_records() {
        let sheets = vec![ferrum_css::parse(".hero{view-transition-name:hero}")];
        let dom = ferrum_html::parse("<html><body><div class='hero'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.view_transitions.len(), 1);
        assert_eq!(l.view_transitions[0].name, "hero");
        assert!(l.view_transitions[0].width > 0.0);
    }

    #[test]
    fn table_layout_fixed_uses_equal_columns() {
        let sheets = vec![ferrum_css::parse("table{table-layout:fixed;width:300px}")];
        let dom = ferrum_html::parse(
            "<html><body><table><tr><td style='width:100px'>короткий</td><td>очень длинная ячейка с текстом</td></tr></table></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let cells: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("td"))).collect();
        assert_eq!(cells.len(), 2);
        assert!((cells[0].width - 100.0).abs() < 2.0);
        assert!((cells[1].width - 200.0).abs() < 2.0, "fixed table should ignore intrinsic width: {:?}", cells.iter().map(|c| c.width).collect::<Vec<_>>());
    }

    #[test]
    fn iframe_placeholder_is_rendered() {
        let dom = ferrum_html::parse(
            "<html><body><iframe width='200' height='100' src='page.html'></iframe></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let frame = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("iframe"))).unwrap();
        assert_eq!((frame.width, frame.height), (200.0, 100.0));
        assert!(l.runs.iter().any(|r| r.text == "iframe"));
    }

    #[test]
    fn range_color_date_number_controls() {
        let dom = ferrum_html::parse(
            "<html><body><input type='range' min='0' max='100' value='75'>\
             <input type='color' value='#ff0000'>\
             <input type='date'>\
             <input type='number' value='42'></body></html>",
        );
        let l = layout(&dom, &[], 500.0);
        let controls: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("input"))).collect();
        assert_eq!(controls.len(), 4);
        assert_eq!((controls[0].width, controls[0].height), (160.0, 24.0));
        assert_eq!((controls[1].width, controls[1].height), (36.0, 28.0));
        assert!(l.runs.iter().any(|r| r.text.contains("гггг-мм-дд")));
        assert!(l.runs.iter().any(|r| r.text.contains("42")));
        assert!(l.boxes.iter().any(|b| b.node.is_none() && b.style.background == 0xffff_0000));
    }

    #[test]
    fn scroll_behavior_and_margin_records() {
        let sheets = vec![ferrum_css::parse(
            ".s{scroll-behavior:smooth;scroll-margin-top:24px;overflow:auto}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='s'>прокрутка</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.scrolls.len(), 1);
        assert_eq!(l.scrolls[0].behavior, "smooth");
        assert_eq!(l.scrolls[0].margin_top, 24.0);
    }

    #[test]
    fn svg_pattern_mask_filter_records() {
        let dom = ferrum_html::parse(
            "<html><body><svg width='100' height='100' viewBox='0 0 100 100'><defs>\
             <pattern id='p'/><mask id='m'/><filter id='f'/></defs></svg></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        let kinds: Vec<&str> = l.svg_paints.iter().map(|p| p.kind.as_str()).collect();
        assert!(kinds.contains(&"pattern") && kinds.contains(&"mask") && kinds.contains(&"filter"));
        assert!(l.svg_paints.iter().all(|p| !p.id.is_empty()));
    }

    #[test]
    fn drop_shadow_blend_and_stronger_backdrop_records() {
        let sheets = vec![ferrum_css::parse(
            ".fx{width:100px;height:40px;filter:drop-shadow(2px 3px 4px #000000);\
             backdrop-filter:blur(8px);mix-blend-mode:multiply}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='fx'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert!(l.filters.iter().any(|f| f.kind == "drop-shadow" && f.params.len() >= 3));
        assert!(l.blends.iter().any(|b| b.mode == "multiply"));
        assert!(l.boxes.iter().any(|b| b.node.is_none()
            && (b.style.background >> 24) > 0x18 && (b.style.background >> 24) < 0x50));
    }

    #[test]
    fn svg_gradient_defs_and_fill_links() {
        let dom = ferrum_html::parse(
            "<html><body><svg width='100' height='100' viewBox='0 0 100 100'>\
             <defs><linearGradient id='g'><stop offset='0%' stop-color='#ff0000'/>\
             <stop offset='100%' stop-color='#0000ff'/></linearGradient></defs>\
             <rect x='0' y='0' width='50' height='50' fill='url(#g)'/></svg></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        assert_eq!(l.svg_gradients.len(), 1);
        assert_eq!(l.svg_gradients[0].id, "g");
        assert_eq!(l.svg_gradients[0].stops.len(), 2);
        assert_eq!(l.svg_fill_links.len(), 1);
        assert_eq!(l.svg_fill_links[0].gradient_id, "g");
    }

    #[test]
    fn container_queries_filter_by_width() {
        let sheets = vec![ferrum_css::parse(
            "@container (min-width:400px){div{color:#ff0000}}",
        )];
        let dom = ferrum_html::parse("<html><body><div>x</div></body></html>");
        let narrow = layout(&dom, &sheets, 300.0);
        let wide = layout(&dom, &sheets, 500.0);
        assert_ne!(narrow.runs[0].style.color, 0xffff_0000);
        assert_eq!(wide.runs[0].style.color, 0xffff_0000);
    }

    #[test]
    fn hsl_colors_are_parsed() {
        let sheets = vec![ferrum_css::parse("div{color:hsl(0, 100%, 50%);background:hsl(240, 100%, 50%)}")];
        let dom = ferrum_html::parse("<html><body><div>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.runs[0].style.color, 0xffff_0000);
        let box_ = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div"))).unwrap();
        assert_eq!(box_.style.background, 0xff00_00ff);
    }

    #[test]
    fn extended_pseudo_and_attribute_selectors() {
        let sheets = vec![ferrum_css::parse(
            ".item:is(.a,.b){color:#ff0000}\
             .item:where(.c){font-weight:700}\
             p:first-of-type{background:#00ff00}\
             span:only-child{color:#0000ff}\
             input[data-role^='ad']{background:#ffff00}\
             [data-end$='x']{border-color:#ff00ff}\
             [data-mid*='oo']{opacity:0.5}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='item b'>B</div><div class='item c'>C</div>\
             <p>первый</p><p>второй</p><div><span>один</span></div>\
             <input data-role='admin'><div data-end='x' data-mid='foobar'>z</div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let run = |text: &str| l.runs.iter().find(|r| r.text.trim() == text).unwrap();
        assert_eq!(run("B").style.color, 0xffff_0000);
        assert!(run("C").style.font_weight >= 700);
        assert_eq!(run("первый").style.background, 0xff00_ff00);
        assert_eq!(run("второй").style.background, 0);
        assert_eq!(run("один").style.color, 0xff00_00ff);
        assert!(l.boxes.iter().any(|b| b.node.is_some_and(|n| dom.tag(n) == Some("input")
            && b.style.background == 0xffff_ff00)));
        assert!(l.boxes.iter().any(|b| b.node.is_some_and(|n| dom.attr(n, "data-end") == Some("x"))
            && (b.style.border_color & 0xff_ffff) == 0xff_00ff && (b.style.opacity - 0.5).abs() < 0.01));
    }

    #[test]
    fn attr_function_in_generated_content() {
        let sheets = vec![ferrum_css::parse(".tag::before{content:'[' attr(data-label) ']'}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='tag' data-label='МЕТКА'>x</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains("МЕТКА")), "attr() content missing: {texts:?}");
        assert!(texts.iter().any(|t| t.contains('[') || t.contains(']')));
    }

    #[test]
    fn css_math_functions_reach_layout() {
        let sheets = vec![ferrum_css::parse(
            ".calc{width:calc(200px + 20px)}.min{width:min(340px, 50%)}.clamp{width:clamp(50px, 25%, 300px)}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='calc'>a</div><div class='min'>b</div><div class='clamp'>c</div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let b = |class: &str| -> &Box {
            l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some(class))).unwrap()
        };
        assert_eq!(b("calc").width, 220.0);
        assert_eq!(b("min").width, 340.0);
        assert_eq!(b("clamp").width, 200.0);
    }

    #[test]
    fn scroll_snap_and_writing_mode_records() {
        let sheets = vec![ferrum_css::parse(
            ".snap{scroll-snap-type:y mandatory;scroll-snap-align:start}\
             .vert{writing-mode:vertical-rl;width:80px;height:80px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='snap'>прокрутка</div><div class='vert'>вертикаль</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.scroll_snaps.len(), 1);
        assert_eq!(l.scroll_snaps[0].snap_type, "y mandatory");
        assert_eq!(l.scroll_snaps[0].align, "start");
        assert_eq!(l.writing_modes.len(), 1);
        assert_eq!(l.writing_modes[0].mode, "vertical-rl");
    }

    #[test]
    fn svg_image_and_use_records() {
        let dom = ferrum_html::parse(
            "<html><body><svg width='100' height='100' viewBox='0 0 100 100'>\
             <rect id='box' x='0' y='0' width='20' height='20' fill='#f00'/>\
             <image href='pic.png' x='30' y='10' width='20' height='15'/>\
             <use href='#box' x='50' y='20'/></svg></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        assert_eq!(l.svg_images.len(), 1);
        assert_eq!(l.svg_images[0].href, "pic.png");
        assert_eq!(l.svg_uses.len(), 1);
        assert!(l.svg_uses[0].target.is_some());
        assert_eq!(l.svg_uses[0].target_tag.as_deref(), Some("rect"));
    }

    #[test]
    fn animation_values_interpolate_endpoints() {
        let state = AnimationState {
            node: ferrum_html::NodeId::from(0usize), name: "fade".into(), duration: 2.0, elapsed: 0.0, easing: "linear".into(),
            start: vec![
                ("opacity".into(), "0".into()),
                ("transform".into(), "translate(0px,0px)".into()),
                ("color".into(), "#ff0000".into()),
            ],
            end: vec![
                ("opacity".into(), "1".into()),
                ("transform".into(), "translate(20px,10px)".into()),
                ("color".into(), "#0000ff".into()),
            ],
        };
        assert_eq!(state.value("opacity", 0.0).unwrap().as_number(), Some(0.0));
        assert_eq!(state.value("opacity", 0.5).unwrap().as_number(), Some(0.5));
        assert_eq!(state.value("opacity", 1.0).unwrap().as_number(), Some(1.0));
        let m = state.value("transform", 0.5).unwrap().as_matrix().unwrap();
        assert!((m.e - 10.0).abs() < 0.01 && (m.f - 5.0).abs() < 0.01);
        let c = ferrum_render::rgba(state.value("color", 0.5).unwrap().as_color().unwrap());
        assert!(c[0] > 110 && c[0] < 150 && c[2] > 110 && c[2] < 150, "colour lerp: {:?}", c);
    }

    #[test]
    fn easing_modes_change_progress() {
        let mut state = AnimationState {
            node: ferrum_html::NodeId::from(0usize), name: "x".into(), duration: 1.0, elapsed: 0.0, easing: "ease-in".into(),
            start: vec![("opacity".into(), "0".into())],
            end: vec![("opacity".into(), "1".into())],
        };
        assert!((state.value("opacity", 0.5).unwrap().as_number().unwrap() - 0.25).abs() < 0.01);
        state.easing = "ease-out".into();
        assert!((state.value("opacity", 0.5).unwrap().as_number().unwrap() - 0.75).abs() < 0.01);
        state.easing = "ease".into();
        assert!((state.value("opacity", 0.5).unwrap().as_number().unwrap() - 0.5).abs() < 0.01);
    }

    #[test]
    fn advance_animations_updates_layout_state() {
        let sheets = vec![ferrum_css::parse(
            "@keyframes fade{from{opacity:0}to{opacity:1}}div{animation:fade 2s linear}",
        )];
        let dom = ferrum_html::parse("<html><body><div>x</div></body></html>");
        let mut l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.animation_states.len(), 1);
        let half = l.advance_animations(1.0);
        assert!(half.iter().any(|(_, p, v)| p == "opacity"
            && (v.as_number().unwrap() - 0.5).abs() < 0.01));
        let full = l.advance_animations(1.0);
        assert!(full.iter().any(|(_, p, v)| p == "opacity" && v.as_number() == Some(1.0)));
    }

    #[test]
    fn transition_becomes_record() {
        let sheets = vec![ferrum_css::parse("div{transition:opacity 0.5s}")];
        let dom = ferrum_html::parse("<html><body><div>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.animations.len(), 1);
        assert!(l.animations[0].is_transition);
        assert!((l.animations[0].duration - 0.5).abs() < 0.01);
    }

    #[test]
    fn nth_child_not_and_empty_selectors() {
        let sheets = vec![ferrum_css::parse(
            ".list li:nth-child(2){color:#ff0000}\
             .list li:not(.x){font-weight:700}\
             li:empty{background:#00ff00}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><ul class='list'><li>один</li><li>два</li><li class='x'>три</li><li></li></ul></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let color_of = |text: &str| -> u32 {
            l.runs.iter().find(|r| r.text.trim() == text).unwrap().style.color
        };
        assert_eq!(color_of("один"), 0xff00_0000 | 0);
        assert_eq!(color_of("два"), 0xffff_0000);
        assert!(l.runs.iter().find(|r| r.text.trim() == "три").unwrap().style.font_weight < 700);
        assert!(l.boxes.iter().any(|b| b.node.is_some_and(|n| dom.tag(n) == Some("li")
            && b.style.background == 0xff00_ff00)));
    }

    #[test]
    fn hover_state_is_not_applied_statically() {
        let sheets = vec![ferrum_css::parse("a:hover{color:#ff0000}")];
        let dom = ferrum_html::parse("<html><body><a href='#'>ссылка</a></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let run = l.runs.iter().find(|r| r.text.contains("ссылка")).unwrap();
        assert_ne!(run.style.color, 0xffff_0000);
    }

    #[test]
    fn flex_wrap_creates_multiple_rows() {
        let sheets = vec![ferrum_css::parse(
            ".row{display:flex;flex-wrap:wrap;gap:8px;width:120px;height:100px;align-content:center}\
             .row div{width:50px;height:20px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='row'><div>a</div><div>b</div><div>c</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 3);
        assert!(items[0].y == items[1].y && items[2].y > items[0].y, "third item should wrap");
        let row = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("row"))).unwrap();
        assert!(items[0].y > row.y + 4.0, "align-content:center should offset the rows");
    }

    #[test]
    fn aspect_ratio_sets_height() {
        let sheets = vec![ferrum_css::parse(".box{width:100px;aspect-ratio:2 / 1}")];
        let dom = ferrum_html::parse("<html><body><div class='box'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let box_ = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("box"))).unwrap();
        assert!((box_.height - 50.0).abs() < 1.0, "aspect-ratio height: {}", box_.height);
    }

    #[test]
    fn object_position_offsets_contained_image() {
        let dom = ferrum_html::parse(
            "<html><body><div><img width='60' height='45' style='width:100px;height:80px;object-fit:contain;object-position:bottom' src='x'></div></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        let img = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img"))).unwrap();
        assert!(img.y > 10.0, "object-position:bottom should push the image: {}", img.y);
        assert!(l.image_hints.iter().any(|h| h.position == "bottom"));
    }

    #[test]
    fn text_decoration_styles_and_emphasis() {
        let sheets = vec![ferrum_css::parse(
            ".w{text-decoration:underline;text-decoration-style:wavy;text-emphasis:filled dot}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><span class='w'>ABCDE</span></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let small = l.boxes.iter().filter(|b| b.node.is_none() && b.height == 1.0 && b.width <= 4.0).count();
        let dots = l.boxes.iter().filter(|b| b.node.is_none() && b.width == 2.0 && b.height == 2.0).count();
        assert!(small >= 5, "wavy underline segments missing: {small}");
        assert!(dots >= 5, "text-emphasis marks missing: {dots}");
    }

    #[test]
    fn very_long_urls_wrap_at_separators_within_box() {
        let sheets = vec![ferrum_css::parse(".u{width:80px;overflow-wrap:anywhere}")];
        let url = "https://example.com/very/long/path/to/a/document?query=abcdefghijklmnop";
        let dom = ferrum_html::parse(&format!(
            "<html><body><div class='u'>{url}</div></body></html>"
        ));
        let l = layout(&dom, &sheets, 300.0);
        let runs: Vec<&Run> = l.runs.iter().filter(|r| !r.text.is_empty()).collect();
        assert!(runs.len() > 4, "URL should wrap into several runs");
        assert!(runs.iter().all(|r| r.width <= 81.0), "runs overflow the 80px box");
        assert!(runs.iter().any(|r| r.text.ends_with('/') || r.text.ends_with('.')
            || r.text.ends_with('?') || r.text.ends_with('=')),
            "prefer natural URL separators when breaking");
    }

    #[test]
    fn long_urls_break_without_destroying_short_words() {
        let sheets = vec![ferrum_css::parse(".n{width:100px}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='n'>https://example.com/очень/длинный/путь/к/странице</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let runs: Vec<&Run> = l.runs.iter().filter(|r| !r.text.trim().is_empty()).collect();
        assert!(runs.len() > 2, "long URL should wrap into several runs");
        assert!(runs.iter().all(|r| r.width <= 101.0), "runs must stay inside the box");
    }

    #[test]
    fn select_renders_only_the_selected_option() {
        let dom = ferrum_html::parse(
            "<html><body><select><option>English (en-US)</option><option selected>Русский</option><option>日本語</option></select></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let texts: Vec<&str> = l.runs.iter().map(|r| r.text.as_str()).collect();
        assert!(texts.iter().any(|t| t.contains("Русский")));
        assert!(!texts.iter().any(|t| t.contains("English") || t.contains("日本語")));
        let control = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("select"))).unwrap();
        assert!(control.width < 220.0, "select must not size to all options: {}", control.width);
    }

    #[test]
    fn clipped_hidden_label_is_skipped() {
        let sheets = vec![ferrum_css::parse(
            ".hidden{clip:rect(0 0 0 0);height:1px;position:absolute;width:1px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><label class='hidden'>Language</label><div>visible</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        assert!(!l.runs.iter().any(|r| r.text.contains("Language")));
        assert!(l.runs.iter().any(|r| r.text.contains("visible")));
    }

    #[test]
    fn clip_path_and_mask_image_records() {
        let sheets = vec![ferrum_css::parse(
            ".clip{width:100px;height:60px;clip-path:inset(10px)}\
             .mask{width:100px;height:60px;mask-image:linear-gradient(to right,#000,#fff)}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='clip'>a</div><div class='mask'>b</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.clips.len(), 1);
        assert_eq!(l.clips[0].kind, "inset");
        assert_eq!(l.masks.len(), 1);
        assert!(l.masks[0].horizontal);
        assert_eq!(l.masks[0].stops.len(), 2);
    }

    #[test]
    fn sticky_and_inset_shorthand() {
        let sheets = vec![ferrum_css::parse(".s{position:sticky;inset:10px 0px 10px 20px}")];
        let dom = ferrum_html::parse(
            "<html><body><div>обычный</div><div class='s'>липкий</div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        assert_eq!(l.sticky.len(), 1);
        let normal = l.boxes.iter().find(|b| b.node.is_some_and(|n| {
            dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()
                && dom.text_content(n).trim() == "обычный"
        })).unwrap();
        let sticky_box = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("s"))).unwrap();
        assert!((sticky_box.x - normal.x - 20.0).abs() < 1.0, "inset left missing: {}", sticky_box.x);
    }

    #[test]
    fn white_space_pre_wrap_keeps_lines_and_tabs() {
        let sheets = vec![ferrum_css::parse(".pre{white-space:pre-wrap;tab-size:4;width:120px}")];
        let dom = ferrum_html::parse("<html><body><div class='pre'>a\tb\nc</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let a = l.runs.iter().find(|r| r.text.starts_with('a')).unwrap();
        let b = l.runs.iter().find(|r| r.text.starts_with('b')).unwrap();
        let c = l.runs.iter().find(|r| r.text.starts_with('c')).unwrap();
        assert!(c.y > a.y, "newlines in pre-wrap must break lines");
        assert!(b.x > a.x + 10.0, "tab-size should advance the cursor");
    }

    #[test]
    fn word_break_all_and_hyphens() {
        let sheets = vec![ferrum_css::parse(
            ".all{width:40px;word-break:break-all}.hy{width:40px;hyphens:auto}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='all'>abcdefghij</div><div class='hy'>abcdefghij</div></body></html>",
        );
        let l = layout(&dom, &sheets, 200.0);
        let all_runs = l.runs.iter().filter(|r| r.text.chars().all(|c| c.is_ascii_lowercase())).count();
        assert!(all_runs >= 4, "break-all should split into many runs: {all_runs}");
        assert!(l.runs.iter().any(|r| r.text.ends_with('-')), "hyphens should insert a mark");
    }

    #[test]
    fn text_indent_shifts_first_line_only() {
        let sheets = vec![ferrum_css::parse(".ind{text-indent:30px;width:200px}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='ind'>первая строка очень длинная и перенесётся сюда</div></body></html>",
        );
        let l = layout(&dom, &sheets, 250.0);
        let runs: Vec<&Run> = l.runs.iter().filter(|r| !r.text.trim().is_empty()).collect();
        assert!(runs.len() > 1);
        let first_y = runs.iter().map(|r| r.y).fold(f32::MAX, f32::min);
        let last_y = runs.iter().map(|r| r.y).fold(f32::MIN, f32::max);
        let first = runs.iter().find(|r| r.y == first_y).unwrap();
        let last = runs.iter().find(|r| r.y == last_y).unwrap();
        assert!(first.x > last.x + 20.0, "text-indent should shift the first line");
    }

    #[test]
    fn table_colspan_and_rowspan() {
        let dom = ferrum_html::parse(
            "<html><body><table style='width:400px;border-collapse:collapse'>\
             <tr><th colspan='2'>Оба</th><th>Третий</th></tr>\
             <tr><td rowspan='2'>Две строки</td><td>B</td><td>C</td></tr>\
             <tr><td>D</td><td>E</td></tr></table></body></html>",
        );
        let l = layout(&dom, &[], 500.0);
        let cells: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| matches!(dom.tag(n), Some("th" | "td"))))
            .collect();
        assert_eq!(cells.len(), 7, "expected seven cells");
        let head = cells.iter().find(|b| dom.text_content(b.node.unwrap()).trim() == "Оба").unwrap();
        let third = cells.iter().find(|b| dom.text_content(b.node.unwrap()).trim() == "Третий").unwrap();
        assert!(head.width > third.width * 1.6, "colspan should widen the header: {} vs {}", head.width, third.width);
        let span = cells.iter().find(|b| dom.text_content(b.node.unwrap()).trim() == "Две строки").unwrap();
        let normal = cells.iter().find(|b| dom.text_content(b.node.unwrap()).trim() == "B").unwrap();
        assert!(span.height > normal.height * 1.5, "rowspan should span two rows: {} vs {}", span.height, normal.height);
        let d = cells.iter().find(|b| dom.text_content(b.node.unwrap()).trim() == "D").unwrap();
        assert!(d.x > span.x + span.width - 1.0, "cells should start after the rowspan cell");
    }

    #[test]
    fn svg_shapes_are_recorded_with_viewbox_scaling() {
        let dom = ferrum_html::parse(
            "<html><body><svg width='200' height='100' viewBox='0 0 100 50'>\
             <rect x='10' y='5' width='20' height='10' fill='#ff0000'/>\
             <circle cx='50' cy='25' r='8' fill='blue'/>\
             <line x1='0' y1='0' x2='100' y2='50' stroke='black' stroke-width='2'/>\
             <polygon points='60,5 90,5 90,45' fill='#00ff00'/>\
             <path d='M0 0 L10 0 L10 10 Z' fill='black'/></svg></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        assert_eq!(l.svg_shapes.len(), 5, "all SVG children should be recorded");
        let rect = l.svg_shapes.iter().find(|s| matches!(s.primitive, SvgPrimitive::Rect { .. })).unwrap();
        assert!((rect.scale_x - 2.0).abs() < 0.01 && (rect.scale_y - 2.0).abs() < 0.01,
            "scale {} {}", rect.scale_x, rect.scale_y);
        assert!(l.boxes.iter().any(|b| (b.x - 28.0).abs() < 1.0 && b.width == 40.0),
            "rect should be drawn at svg_x + 10*2 with width 20*2");
        assert!(matches!(rect.primitive, SvgPrimitive::Rect { fill, .. } if fill == 0xffff_0000));
        assert!(l.svg_shapes.iter().any(|s| matches!(s.primitive, SvgPrimitive::Path { .. })));
    }

    #[test]
    fn linear_gradient_records_stops_and_strips() {
        let sheets = vec![ferrum_css::parse(
            ".grad{width:100px;height:40px;background-image:linear-gradient(to right,#ff0000,#0000ff)}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='grad'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.gradients.len(), 1);
        assert!(l.gradients[0].horizontal);
        assert_eq!(l.gradients[0].stops.len(), 2);
        let strips = l.boxes.iter().filter(|b| b.node.is_none() && b.height == 40.0 && b.width <= 4.0).count();
        assert!(strips >= 30, "gradient strips missing: {strips}");
    }

    #[test]
    fn column_count_distributes_children() {
        let sheets = vec![ferrum_css::parse(".cols{column-count:2;column-gap:10px}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='cols'><div>a</div><div>b</div><div>c</div><div>d</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 420.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 4);
        assert!(items[0].x < items[1].x && items[2].x == items[0].x, "children should fill columns left-to-right");
    }

    #[test]
    fn overflow_auto_adds_scrollbar() {
        let sheets = vec![ferrum_css::parse(".scroll{width:100px;height:40px;overflow:auto}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='scroll'><div style='height:300px'>cony</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let bars = l.boxes.iter().filter(|b| b.node.is_none() && b.width == 8.0 && b.height > 0.0).count();
        assert!(bars >= 2, "scrollbar track and thumb missing: {bars}");
    }

    #[test]
    fn box_sizing_min_width_and_percent_max_width() {
        let sheets = vec![ferrum_css::parse(
            ".borderbox{box-sizing:border-box;width:100px;height:40px;padding:10px;border:2px solid #000000}\
             .contentbox{box-sizing:content-box;width:100px;padding:10px;border:2px solid #000000}\
             .pct{max-width:50%}.min{min-width:250px;width:50px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='borderbox'>a</div><div class='contentbox'>b</div>\
             <div class='pct'>c</div><div class='min'>d</div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let by_class = |name: &str| -> &Box {
            l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some(name))).unwrap()
        };
        assert_eq!(by_class("borderbox").width, 100.0);
        assert_eq!(by_class("borderbox").height, 40.0);
        assert_eq!(by_class("contentbox").width, 124.0);
        assert_eq!(by_class("pct").width, 200.0, "50% of 400px viewport");
        assert_eq!(by_class("min").width, 250.0, "min-width must win over width");
    }

    #[test]
    fn nowrap_keeps_one_run_and_ellipsizes() {
        let sheets = vec![ferrum_css::parse(
            ".one{width:80px;height:24px;overflow:hidden;white-space:nowrap;text-overflow:ellipsis}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='one'>очень длинная строка без переносов</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let visible: Vec<&Run> = l.runs.iter().filter(|r| !r.text.is_empty()).collect();
        assert_eq!(visible.len(), 1, "nowrap should produce one run: {:?}", run_texts(&l));
        assert!(visible[0].text.ends_with('…'), "ellipsis missing: {}", visible[0].text);
    }

    #[test]
    fn image_rendering_hint_is_recorded() {
        let sheets = vec![ferrum_css::parse("img{image-rendering:pixelated}")];
        let dom = ferrum_html::parse("<html><body><img width='10' height='10' src='x'></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert!(l.image_hints.iter().any(|h| h.rendering == "pixelated"));
    }

    #[test]
    fn media_queries_follow_viewport_width() {
        let sheets = vec![ferrum_css::parse(
            "@media (max-width: 400px){div{color:#ff0000}}@media (min-width: 401px){div{color:#0000ff}}",
        )];
        let dom = ferrum_html::parse("<html><body><div>адаптив</div></body></html>");
        let narrow = layout(&dom, &sheets, 320.0);
        let wide = layout(&dom, &sheets, 800.0);
        assert_eq!(narrow.runs[0].style.color, 0xffff_0000);
        assert_eq!(wide.runs[0].style.color, 0xff00_00ff);
    }

    #[test]
    fn pseudo_elements_insert_content() {
        let sheets = vec![ferrum_css::parse(
            ".tag::before{content:'→ ';color:#ff0000}.tag::after{content:' ←';color:#0000ff}",
        )];
        let dom = ferrum_html::parse("<html><body><div class='tag'>проверка</div></body></html>");
        let l = layout(&dom, &sheets, 400.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains('→')), "before content missing: {texts:?}");
        assert!(texts.iter().any(|t| t.contains('←')), "after content missing: {texts:?}");
        assert!(l.runs.iter().any(|r| r.text.contains('→') && r.style.color == 0xffff_0000));
        assert!(l.runs.iter().any(|r| r.text.contains('←') && r.style.color == 0xff00_00ff));
    }

    #[test]
    fn basic_grid_places_items_in_columns() {
        let sheets = vec![ferrum_css::parse(
            ".grid{display:grid;grid-template-columns:repeat(3, 60px);gap:10px}.grid div{height:20px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='grid'><div>a</div><div>b</div><div>c</div><div>d</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 500.0);
        let items: Vec<&Box> = l.boxes.iter()
            .filter(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()))
            .collect();
        assert_eq!(items.len(), 4);
        assert!(items[0].x < items[1].x && items[1].x < items[2].x);
        assert!(items[3].y > items[0].y && items[3].x == items[0].x, "grid should wrap to next row");
        assert!(items.iter().all(|b| (b.width - 60.0).abs() < 0.1),
            "grid cells must use column widths: {:?}", items.iter().map(|b| b.width).collect::<Vec<_>>());
        let grid = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("grid"))).unwrap();
        assert!((grid.height - 50.0).abs() < 5.0, "grid height: {}", grid.height);
    }

    #[test]
    fn ellipsis_marks_truncated_text() {
        let sheets = vec![ferrum_css::parse(
            ".clip{width:60px;height:30px;overflow:hidden;text-overflow:ellipsis}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div class='clip'>очень длинный текст</div></body></html>",
        );
        let l = layout(&dom, &sheets, 200.0);
        assert!(l.runs.iter().any(|r| r.text.ends_with('…')), "ellipsis missing: {:?}", run_texts(&l));
    }

    #[test]
    fn overflow_auto_does_not_clip() {
        let sheets = vec![ferrum_css::parse(".scroll{width:100px;height:40px;overflow:auto}")];
        let dom = ferrum_html::parse(
            "<html><body><div class='scroll'><div style='width:300px;height:120px'>long</div></div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let inner = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "style").is_some())).unwrap();
        assert_eq!(inner.width, 300.0, "overflow:auto must not clip");
    }

    #[test]
    fn short_hex_colors_are_expanded() {
        let sheets = vec![ferrum_css::parse(".card{background:#fff;color:#123}")];
        let dom = ferrum_html::parse("<html><body><div class='card'>card</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let card = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("card"))).unwrap();
        assert_eq!(card.style.background, 0xffff_ffff);
        assert_eq!(card.style.color, 0xff11_2233);
    }

    #[test]
    fn opacity_scales_box_colors() {
        let sheets = vec![ferrum_css::parse(".ghost{opacity:0.5;background:#ffffff;color:#000000}")];
        let dom = ferrum_html::parse("<html><body><div class='ghost'>призрак</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let box_ = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("ghost"))).unwrap();
        assert_eq!(box_.style.background >> 24, 128, "opacity must fade background");
        assert_eq!(box_.style.color >> 24, 128, "opacity must fade text colour");
    }

    #[test]
    fn text_shadow_adds_offset_run() {
        let sheets = vec![ferrum_css::parse(".sh{text-shadow:2px 2px #000000}")];
        let dom = ferrum_html::parse("<html><body><div class='sh'>TEXT</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let runs: Vec<&Run> = l.runs.iter().filter(|r| r.text == "TEXT").collect();
        assert_eq!(runs.len(), 2, "expected a shadow run and a main run");
        assert!(runs[0].x > runs[1].x && runs[0].y > runs[1].y, "shadow must be offset");
        assert!((runs[0].style.color >> 24) < 255);
    }

    #[test]
    fn box_shadow_emits_layers() {
        let sheets = vec![ferrum_css::parse(".card{box-shadow:0 6px 18px #000000;background:#ffffff}")];
        let dom = ferrum_html::parse("<html><body><div class='card'>card</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let layers = l.boxes.iter().filter(|b| b.node.is_none() && (b.style.background >> 24) != 0
            && b.height > 0.0).count();
        assert!(layers >= 3, "box-shadow layers missing: {layers}");
    }

    #[test]
    fn dashed_border_is_built_from_segments() {
        let sheets = vec![ferrum_css::parse(".dash{border:2px solid #000000;border-style:dashed;width:100px;height:40px}")];
        let dom = ferrum_html::parse("<html><body><div class='dash'>x</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let card = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.attr(n, "class") == Some("dash"))).unwrap();
        assert_eq!(card.style.border_width.top, 0.0, "solid border must be replaced");
        let dashes = l.boxes.iter().filter(|b| b.node.is_none() && b.style.background == 0xff00_0000
            && b.height <= 2.1 && b.width <= 6.1).count();
        assert!(dashes >= 10, "dashed segments missing: {dashes}");
    }

    #[test]
    fn background_image_is_exposed_to_host() {
        let sheets = vec![ferrum_css::parse(".bg{background-image:url(bg.png);width:100px;height:40px}")];
        let dom = ferrum_html::parse("<html><body><div class='bg'>photo</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        assert_eq!(l.background_images.len(), 1);
        let bg = &l.background_images[0];
        assert_eq!(bg.url, "bg.png");
        assert_eq!((bg.width, bg.height), (100.0, 40.0));
    }

    #[test]
    fn z_index_orders_boxes() {
        let dom = ferrum_html::parse(
            "<html><body><div style='z-index:5'>сверху</div><div>снизу</div></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        let top = l.boxes.iter().position(|b| b.node.is_some_and(|n| dom.text_content(n).trim() == "сверху")).unwrap();
        let bottom = l.boxes.iter().position(|b| b.node.is_some_and(|n| dom.text_content(n).trim() == "снизу")).unwrap();
        assert_eq!(l.boxes[top].z_index, 5);
        assert!(bottom < top, "higher z-index box must be painted later");
    }

    #[test]
    fn letter_spacing_widens_text() {
        let sheets = vec![ferrum_css::parse(".sp{letter-spacing:4px}")];
        let dom = ferrum_html::parse(
            "<html><body><div>привет</div><div class='sp'>привет</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let plain = l.runs.iter().find(|r| r.text == "привет").unwrap();
        let body = l.runs.iter().filter(|r| r.text == "привет").collect::<Vec<_>>();
        assert_eq!(body.len(), 2, "both blocks should keep plain text");
        let spaced = body[1];
        assert!(spaced.width > plain.width + 10.0, "letter-spacing ignored: {} vs {}", spaced.width, plain.width);
    }

    #[test]
    fn list_style_types() {
        let sheets = vec![ferrum_css::parse(
            "ul.square{list-style-type:square}ol.alpha{list-style-type:lower-alpha}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><ul class='square'><li>один</li></ul><ol class='alpha'><li>раз</li><li>два</li></ol></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.contains("■")), "square marker missing");
        assert!(texts.iter().any(|t| t.trim_start().starts_with("a.")), "alpha marker missing");
        assert!(texts.iter().any(|t| t.trim_start().starts_with("b.")));
    }

    #[test]
    fn relative_and_absolute_positioning() {
        let sheets = vec![ferrum_css::parse(
            ".rel{position:relative;left:20px;top:10px}.abs{position:absolute;left:100px;top:40px}",
        )];
        let dom = ferrum_html::parse(
            "<html><body><div style='height:1px'>обычный</div><div class='rel'>сдвинут</div><div class='abs'>абсолют</div><div>после</div></body></html>",
        );
        let l = layout(&dom, &sheets, 400.0);
        let text_box = |needle: &str| -> &Box {
            l.boxes.iter().find(|b| b.node.is_some_and(|n| {
                dom.tag(n) == Some("div") && dom.text_content(n).trim() == needle
            })).unwrap()
        };
        let normal = text_box("обычный");
        let shifted = text_box("сдвинут");
        let absolute = text_box("абсолют");
        let after = text_box("после");
        assert!((shifted.x - normal.x - 20.0).abs() < 1.0, "relative left ignored");
        assert!((shifted.y - normal.y - 11.0).abs() < 2.0, "relative top ignored");
        assert!((absolute.x - 108.0).abs() < 1.0, "absolute left ignored: {}", absolute.x);
        assert!(after.y < absolute.y + 1.0, "absolute box must not consume flow space");
    }

    #[test]
    fn vertical_align_moves_inline_image() {
        let dom = ferrum_html::parse(
            "<html><body><div>текст <img width='20' height='20' style='vertical-align:top' src='a'> после</div></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let img = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("img"))).unwrap();
        let run = l.runs.iter().find(|r| r.text.contains("текст")).unwrap();
        assert!(img.y - run.y < 8.0, "vertical-align:top should lift the image: {} vs {}", img.y, run.y);
    }

    #[test]
    fn float_left_shifts_following_text() {
        let dom = ferrum_html::parse(
            "<html><body><div style='float:left;width:60px;height:40px;background:#ff0000'>картинка</div>\
             <div>текст который должен обтекать поплавок и идти правее</div></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let run = l.runs.iter().find(|r| r.text.contains("текст")).unwrap();
        assert!(run.x > 60.0, "text should wrap around float: {}", run.x);
        let floated = l.boxes.iter().find(|b| b.style.background == 0xffff_0000).unwrap();
        assert_eq!(floated.x, 8.0);
    }

    #[test]
    fn absolute_position_uses_nearest_positioned_ancestor() {
        let dom = ferrum_html::parse(
            "<html><body><div style='position:relative;width:200px;height:100px'>\
             <div style='position:absolute;right:10px;top:10px;width:40px'>правый</div></div></body></html>",
        );
        let l = layout(&dom, &[], 400.0);
        let inner = l.boxes.iter().find(|b| b.node.is_some_and(|n| {
            dom.attr(n, "style").unwrap_or("").contains("absolute")
        })).unwrap();
        assert!((inner.x - 158.0).abs() < 1.0, "right offset from ancestor failed: x={} y={}", inner.x, inner.y);
        assert!((inner.y - 18.0).abs() < 1.0, "top offset from ancestor failed: {}", inner.y);
    }

    #[test]
    fn textarea_keeps_its_lines() {
        let dom = ferrum_html::parse(
            "<html><body><textarea>Первая\nВторая</textarea></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        let texts = run_texts(&l);
        assert!(texts.iter().any(|t| t.trim() == "Первая"), "first textarea line missing");
        assert!(texts.iter().any(|t| t.trim() == "Вторая"), "second textarea line missing");
    }

    #[test]
    fn css_variables_resolve_to_colors() {
        let sheets = vec![ferrum_css::parse(
            ":root{--card:#ffffff;--ink:#123456}div{background:var(--card);color:var(--ink);border:1px solid #000000}",
        )];
        let dom = ferrum_html::parse("<html><body><div>карточка</div></body></html>");
        let l = layout(&dom, &sheets, 300.0);
        let div = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div"))).unwrap();
        assert_eq!(div.style.background, 0xffff_ffff);
        assert_eq!(div.style.color, 0xff12_3456);
        assert_eq!(div.style.border_color, 0xff00_0000);
        assert!(div.style.border_width.top > 0.0);
    }

    #[test]
    fn flex_parent_centers_its_child() {
        let sheets = vec![ferrum_css::parse(
            "body{display:flex;justify-content:center}div{width:120px}",
        )];
        let dom = ferrum_html::parse("<html><body><div>центр</div></body></html>");
        let l = layout(&dom, &sheets, 500.0);
        let div = l.boxes.iter().find(|b| b.node.is_some_and(|n| dom.tag(n) == Some("div"))).unwrap();
        assert!(div.x > 180.0 && div.x < 200.0, "flex centring failed: {}", div.x);
    }

    #[test]
    fn card_gets_shadow_box() {
        let dom = ferrum_html::parse(
            "<html><body><div style='background:#ffffff;border-radius:12px;width:100px;height:40px'>card</div></body></html>",
        );
        let l = layout(&dom, &[], 300.0);
        assert!(l.boxes.iter().any(|b| b.node.is_none() && (b.style.background >> 24) != 0
            && b.width == 100.0 && b.height > 0.0), "no shadow box behind the card");
        let covers = l.boxes.iter().filter(|b| b.node.is_none() && b.style.background == 0xfff5_f5f5
            && b.height < 5.0).count();
        assert!(covers >= 16, "rounded corners were not masked: {covers}");
    }
}





#[cfg(test)]
mod debug_tests {
    use super::*;
    #[test]
    fn debug_columns_img() {
        let dom = ferrum_html::parse("<html><body><div style='column-count:2;column-gap:10px;width:240px;background:white'><img width='40' height='30' src='a'><img width='40' height='30' src='b'><img width='40' height='30' src='c'></div></body></html>");
        let l = layout(&dom, &[], 300.0);
    }
}



