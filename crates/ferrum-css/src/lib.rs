//! CSS parser, selector matching and cascade.
//!
//! Covers selectors (`:is/:where/:not/:has/:nth-*`, attribute operators,
//! pseudo-classes), all major at-rules, math/color functions, custom
//! properties, logical properties and a copy-on-write computed style.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use ferrum_html::{Dom, NodeId};

#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub keyframes: Vec<Keyframes>,
    pub layer_order: Vec<String>,
    pub properties: Vec<CustomProperty>,
}

/// A parsed `@font-face` descriptor set. Font faces are kept as synthetic
/// rules so the public `Stylesheet` layout stays stable for downstream crates.
#[derive(Clone, Debug, Default)]
pub struct FontFace {
    pub family: String,
    pub src: String,
    pub weight: String,
    pub style: String,
    pub display: String,
    pub unicode_range: String,
}

impl Stylesheet {
    /// Iterate over `@font-face` declarations in source order.
    pub fn font_faces(&self) -> Vec<FontFace> {
        self.rules.iter()
            .filter(|r| r.selector == "@font-face")
            .map(|r| {
                let find = |key: &str| -> String {
                    r.declarations.iter().rev().find(|(k, _)| k == key)
                        .map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_string())
                        .unwrap_or_default()
                };
                FontFace {
                    family: find("font-family"), src: find("src"),
                    weight: find("font-weight"), style: find("font-style"),
                    display: find("font-display"), unicode_range: find("unicode-range"),
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct CustomProperty {
    pub name: String,
    pub syntax: String,
    pub inherits: bool,
    pub initial: String,
}

#[derive(Clone, Debug)]
pub struct Keyframes {
    pub name: String,
    pub steps: Vec<(String, Vec<(String, String)>)>,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub selector: String,
    pub declarations: Vec<(String, String)>,
    pub origin: usize,
    pub order: usize,
    /// Raw `@media` condition, if this rule came from a media block.
    pub media: Option<String>,
    /// Raw `@container` condition, if this rule came from a container block.
    pub container: Option<String>,
    /// Raw `@supports` condition, if this rule came from a support block.
    pub supports: Option<String>,
    /// Layer name from `@layer`.
    pub layer: Option<String>,
}

pub fn parse(css: &str) -> Stylesheet {
    let clean = strip_comments(css);
    let mut sheet = Stylesheet::default();
    // `@layer a, b;` statements have no block; consume them before scopes.
    let mut prepared = clean.clone().into_bytes();
    let mut at = 0;
    while let Some(rel) = clean[at..].find("@layer") {
        let start = at + rel;
        let tail = &clean[start + 6..];
        let Some(semi) = tail.find(';') else { break; };
        let brace = tail.find('{').unwrap_or(tail.len());
        if semi > brace { at = start + 6; continue; }
        for name in tail[..semi].split(',') {
            let name = name.trim();
            if !name.is_empty() && !sheet.layer_order.iter().any(|l| l == name) {
                sheet.layer_order.push(name.to_string());
            }
        }
        for b in &mut prepared[start..start + 6 + semi + 1] { *b = b' '; }
        at = start + 6 + semi + 1;
    }
    let prepared = String::from_utf8(prepared).unwrap_or(clean);
    parse_scope(&prepared, None, None, None, None, None, &mut sheet);
    sheet
}

/// Find the byte index just after a balanced `}` block body, ignoring braces
/// inside quoted strings.
fn find_block_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut quote = 0u8;
    let mut i = open + 1;
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == quote && (i == 0 || bytes[i - 1] != b'\\') { quote = 0; }
        } else {
            match c {
                b'"' | b'\'' => quote = c,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 { return Some(i + 1); }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn parse_keyframes(name: &str, body: &str, sheet: &mut Stylesheet) {
    let mut steps = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' { i += 1; continue; }
        let head = body[..i].trim().trim_start_matches("from").to_string();
        let mut depth = 1usize;
        let mut end = i + 1;
        while end < bytes.len() && depth > 0 {
            match bytes[end] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            end += 1;
        }
        if depth > 0 { break; }
        let selector = body[..i].trim();
        let decls = parse_declarations(&body[i + 1..end - 1]);
        if !decls.is_empty() {
            steps.push((selector.to_string(), decls));
        }
        let _ = head;
        i = end;
    }
    if !steps.is_empty() {
        sheet.keyframes.push(Keyframes { name: name.to_string(), steps });
    }
}

fn split_top_level(css: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut begin = 0usize;
    for (i, c) in css.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => { out.push(&css[begin..i]); begin = i + 1; }
            _ => {}
        }
    }
    out.push(&css[begin..]);
    out
}

/// Split a rule body into declarations (before, between and after nested
/// blocks) and nested blocks with their prelude (`&:hover`, `@media ...`).
fn split_body(css: &str) -> (String, Vec<(String, String)>) {
    let bytes = css.as_bytes();
    let mut declarations = String::with_capacity(css.len());
    let mut nested = Vec::new();
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' { i += 1; continue; }
        let Some(end) = find_block_end(bytes, i) else { break; };
        let head = css[start..i].trim();
        let (before, selector) = match head.rfind(';') {
            Some(pos) => (&head[..pos + 1], head[pos + 1..].trim()),
            None => ("", head),
        };
        declarations.push_str(before);
        if !selector.is_empty() {
            nested.push((selector.to_string(), css[i + 1..end - 1].to_string()));
        }
        i = end;
        start = end;
    }
    declarations.push_str(css[start..].trim());
    (declarations, nested)
}

/// Combine a parent selector with a nested selector. Each parent in a
/// selector list is combined independently; `&` is replaced in place, and a
/// bare nested selector becomes a descendant selector.
fn combine_selector(parent: &str, child: &str) -> String {
    let child = child.trim();
    split_top_level(parent).into_iter().filter_map(|p| {
        let p = p.trim();
        if p.is_empty() { return None; }
        if child.contains('&') { Some(child.replace('&', p)) }
        else { Some(format!("{p} {child}")) }
    }).collect::<Vec<_>>().join(", ")
}

fn emit_rule(
    selector: &str, declarations: &[(String, String)],
    media: &Option<String>, container: &Option<String>,
    supports: &Option<String>, layer: &Option<String>, sheet: &mut Stylesheet,
) {
    if declarations.is_empty() { return; }
    for selector in split_top_level(selector) {
        let selector = selector.trim();
        if selector.is_empty() { continue; }
        sheet.rules.push(Rule {
            selector: selector.to_string(), declarations: declarations.to_vec(),
            origin: 0, order: sheet.rules.len(),
            media: media.clone(), container: container.clone(),
            supports: supports.clone(), layer: layer.clone(),
        });
    }
}

fn expand_nested(
    parent: &str, body: &str, media: &Option<String>, container: &Option<String>,
    supports: &Option<String>, layer: &Option<String>, sheet: &mut Stylesheet,
) {
    let (decl_text, nested) = split_body(body);
    emit_rule(parent, &parse_declarations(&decl_text), media, container, supports, layer, sheet);
    for (child, child_body) in nested {
        if child.starts_with('@') {
            // Nested at-rules keep the enclosing selector as context.
            let nested = format!("{} {{{}}}", child, child_body);
            parse_scope(&nested, media.clone(), container.clone(),
                supports.clone(), layer.clone(), Some(parent), sheet);
            continue;
        }
        for selector in split_top_level(&child) {
            let expanded = combine_selector(parent, selector);
            if expanded.is_empty() { continue; }
            expand_nested(&expanded, &child_body, media, container, supports, layer, sheet);
        }
    }
}

pub fn supports_ok(condition: &str) -> bool {
    fn eval(raw: &str) -> bool {
        let mut c = raw.trim();
        if let Some(rest) = c.strip_prefix("not ") { return !eval(rest); }
        // Remove only fully enclosing parentheses before looking for logical
        // operators; `(a) and (b)` is not itself enclosed.
        loop {
            if !(c.starts_with('(') && c.ends_with(')')) { break; }
            let inner = &c[1..c.len() - 1];
            if !bracket_balanced(inner) { break; }
            let next = inner.trim();
            if next == c { break; }
            c = next;
        }
        // `or` binds looser than `and`.
        let ors = split_logical(c, " or ");
        if ors.len() > 1 { return ors.iter().any(|p| eval(p)); }
        let ands = split_logical(c, " and ");
        if ands.len() > 1 { return ands.iter().all(|p| eval(p)); }
        if c.is_empty() { return false; }
        if c.starts_with("selector(") { return true; }
        let Some((property, value)) = c.split_once(':') else { return false; };
        let property = property.trim().to_ascii_lowercase();
        const KNOWN: &[&str] = &[
            "color", "background", "background-color", "background-image", "border", "border-color",
            "border-width", "border-radius", "display", "width", "height", "max-width", "min-width",
            "margin", "padding", "font", "font-size", "font-weight", "font-family", "opacity",
            "transform", "filter", "animation", "transition", "flex", "grid", "gap", "overflow",
            "position", "z-index", "text-align", "object-fit", "image-rendering", "inset",
        ];
        KNOWN.contains(&property.as_str()) && !value.trim().is_empty()
    }
    eval(condition)
}

fn bracket_balanced(s: &str) -> bool {
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 { return false; }
    }
    depth == 0
}

/// Evaluate an `@container` size condition against a known inline size.
/// Supports named containers, comparison operators, `and`/`or` and `not`.
/// Conditions that cannot be resolved are ignored rather than dropped.
pub fn container_matches(condition: &str, width: f32) -> bool {
    let mut c = condition.trim();
    if let Some(open) = c.find('(') { c = &c[open..]; }
    let ors = split_logical(c, " or ");
    if ors.len() > 1 { return ors.iter().any(|p| container_term(p, width)); }
    let ands = split_logical(c, " and ");
    if ands.len() > 1 { return ands.iter().all(|p| container_term(p, width)); }
    container_term(c, width)
}

fn split_logical<'a>(s: &'a str, op: &str) -> Vec<&'a str> {
    let bytes = s.as_bytes();
    let needle = op.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && &bytes[i..i + needle.len()] == needle {
            out.push(&s[start..i]);
            i += needle.len();
            start = i;
            continue;
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

fn container_term(term: &str, width: f32) -> bool {
    let mut term = term.trim();
    let negate = term.strip_prefix("not ").is_some();
    if negate { term = term[4..].trim(); }
    while term.starts_with('(') && term.ends_with(')') {
        let inner = &term[1..term.len() - 1];
        if !bracket_balanced(inner) { break; }
        term = inner.trim();
    }
    let key_end = term.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(term.len());
    let key = &term[..key_end];
    let rest = term[key_end..].trim_start();
    let (op, value) = if rest.starts_with(">=") { (">=", &rest[2..]) }
        else if rest.starts_with("<=") { ("<=", &rest[2..]) }
        else if let Some(v) = rest.strip_prefix('>') { (">", v) }
        else if let Some(v) = rest.strip_prefix('<') { ("<", v) }
        else if let Some(v) = rest.strip_prefix(':') { (":", v) }
        else if let Some(v) = rest.strip_prefix('=') { ("=", v) }
        else { return true; };
    let Some(bound) = eval_length(value.trim(), 16.0, width) else { return true; };
    let ok = match (key, op) {
        ("min-width" | "min-height", _) => width >= bound,
        ("max-width" | "max-height", _) => width <= bound,
        ("width" | "inline-size", ":" | "=") => (width - bound).abs() < 0.5,
        ("width" | "inline-size", ">") => width > bound,
        ("width" | "inline-size", "<") => width < bound,
        ("width" | "inline-size", ">=") => width >= bound,
        ("width" | "inline-size", "<=") => width <= bound,
        _ => true,
    };
    if negate { !ok } else { ok }
}

fn parse_scope(
    css: &str, media: Option<String>, container: Option<String>,
    supports: Option<String>, layer: Option<String>, parent: Option<&str>,
    sheet: &mut Stylesheet,
) {
    let bytes = css.as_bytes();
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' { i += 1; continue; }
        let head = css[start..i].trim();
        let Some(end) = find_block_end(bytes, i) else { break; };
        let body = &css[i + 1..end - 1];
        if let Some(condition) = head.strip_prefix("@media") {
            parse_scope(body, Some(condition.trim().to_string()), container.clone(),
                supports.clone(), layer.clone(), parent, sheet);
        } else if let Some(condition) = head.strip_prefix("@container") {
            parse_scope(body, media.clone(), Some(condition.trim().to_string()),
                supports.clone(), layer.clone(), parent, sheet);
        } else if let Some(name) = head.strip_prefix("@keyframes") {
            parse_keyframes(name.trim(), body, sheet);
        } else if let Some(name) = head.strip_prefix("@-webkit-keyframes") {
            parse_keyframes(name.trim(), body, sheet);
        } else if let Some(name) = head.strip_prefix("@property") {
            let decls = parse_declarations(body);
            let find = |key: &str| -> String {
                decls.iter().rev().find(|(k, _)| k == key)
                    .map(|(_, v)| v.trim().trim_matches('"').to_string()).unwrap_or_default()
            };
            let name = name.trim().trim_start_matches("--").to_string();
            if !name.is_empty() {
                sheet.properties.push(CustomProperty {
                    name, syntax: find("syntax"),
                    inherits: find("inherits") != "false",
                    initial: find("initial-value"),
                });
            }
        } else if head.starts_with("@font-face") {
            // Stored as a synthetic rule: downstream crates construct
            // `Stylesheet` literals directly, so no new field can be added.
            let decls = parse_declarations(body);
            sheet.rules.push(Rule {
                selector: "@font-face".to_string(), declarations: decls,
                origin: 0, order: sheet.rules.len(), media: media.clone(),
                container: container.clone(), supports: supports.clone(), layer: layer.clone(),
            });
        } else if let Some(condition) = head.strip_prefix("@supports") {
            if supports_ok(condition.trim()) {
                parse_scope(body, media.clone(), container.clone(),
                    Some(condition.trim().to_string()), layer.clone(), parent, sheet);
            }
        } else if let Some(name) = head.strip_prefix("@layer") {
            let name = name.trim();
            if name.is_empty() {
                // `@layer a, b;` only declares order.
                for part in name.split(',') {
                    let part = part.trim();
                    if !part.is_empty() && !sheet.layer_order.iter().any(|l| l == part) {
                        sheet.layer_order.push(part.to_string());
                    }
                }
            } else {
                if !sheet.layer_order.iter().any(|l| l == name) {
                    sheet.layer_order.push(name.to_string());
                }
                parse_scope(body, media.clone(), container.clone(), supports.clone(),
                    Some(name.to_string()), parent, sheet);
            }
        } else if !head.starts_with('@') {
            let selector = match parent {
                Some(p) => combine_selector(p, head),
                None => head.to_string(),
            };
            if !selector.is_empty() {
                expand_nested(&selector, body, &media, &container, &supports, &layer, sheet);
            }
        }
        i = end;
        start = end;
    }
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = &rest[i + 2..];
        if let Some(j) = rest.find("*/") { rest = &rest[j + 2..]; } else { break; }
    }
    out.push_str(rest);
    out
}

pub fn parse_declarations_public(s: &str) -> Vec<(String, String)> { parse_declarations(s) }

fn parse_declarations(s: &str) -> Vec<(String, String)> {
    // Single pass; semicolons inside functions/strings do not split.
    let bytes = s.as_bytes();
    let mut bounds = Vec::with_capacity(8);
    let mut depth = 0usize;
    let mut quote = 0u8;
    let mut start = 0;
    for (i, c) in bytes.iter().copied().enumerate() {
        if quote != 0 {
            if c == quote && (i == 0 || bytes[i - 1] != b'\\') { quote = 0; }
        } else {
            match c {
                b'"' | b'\'' => quote = c,
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b';' if depth == 0 => { bounds.push(start..i); start = i + 1; }
                _ => {}
            }
        }
    }
    bounds.push(start..bytes.len());
    let mut out = Vec::with_capacity(bounds.len());
    for range in bounds {
        let d = &s[range];
        let Some(colon) = d.find(':') else { continue; };
        let k = d[..colon].trim();
        if k.is_empty() { continue; }
        let v = d[colon + 1..].trim();
        if v.is_empty() { continue; }
        let k = if k.bytes().any(|b| b.is_ascii_uppercase()) {
            k.to_ascii_lowercase()
        } else {
            k.to_string()
        };
        out.push((k, v.to_string()));
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display { #[default] Inline, Block, None, InlineBlock, Flex }

#[derive(Clone, Copy, Debug, Default)]
pub struct Edge { pub top: f32, pub right: f32, pub bottom: f32, pub left: f32 }
impl Edge {
    fn all(v: f32) -> Self { Self { top: v, right: v, bottom: v, left: v } }
    pub fn horizontal(&self) -> f32 { self.left + self.right }
    pub fn vertical(&self) -> f32 { self.top + self.bottom }
}

#[derive(Clone, Debug)]
pub struct ComputedStyle {
    pub display: Display,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub max_width: Option<f32>,
    pub min_width: Option<f32>,
    pub margin: Edge,
    pub padding: Edge,
    pub border_width: Edge,
    pub color: u32,
    pub background: u32,
    pub border_color: u32,
    pub border_radius: f32,
    pub font_size: f32,
    pub font_family: String,
    pub font_weight: u32,
    pub font_style: String,
    pub text_align: String,
    pub text_decoration: String,
    pub text_decoration_style: String,
    pub text_emphasis: String,
    pub line_height: f32,
    pub opacity: f32,
    pub position: String,
    pub flex_direction: String,
    pub justify_content: String,
    pub overflow: String,
    /// Raw `background-image` declaration (usually `url(...)`). The layout
    /// engine records it so the host can load and paint the image later.
    pub background_image: String,
    /// Writing mode and direction, used to resolve logical properties.
    pub writing_mode: String,
    pub direction: String,
    pub inset: Edge,
    /// Registered and inline custom properties, inherited by default.
    pub custom_props: Vec<(String, String)>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline, width: None, height: None, max_width: None, min_width: None,
            margin: Edge::default(), padding: Edge::default(), border_width: Edge::default(),
            color: 0xff00_0000, background: 0, border_color: 0xff88_8888, border_radius: 0.0,
            font_size: 16.0, font_family: "sans-serif".into(), font_weight: 400,
            font_style: "normal".into(), text_align: "start".into(), text_decoration: "none".into(),
            text_decoration_style: "solid".into(), text_emphasis: "none".into(),
            line_height: 1.3, opacity: 1.0, position: "static".into(), flex_direction: "row".into(),
            justify_content: "flex-start".into(), overflow: "visible".into(),
            background_image: String::new(),
            writing_mode: "horizontal-tb".into(), direction: "ltr".into(),
            inset: Edge::default(), custom_props: Vec::new(),
        }
    }
}

/// A complex selector is a chain of compounds preceded by a combinator.
/// The first combinator is `\0`; the rest are ' ', '>', '+' or '~'.
fn split_complex(selector: &str) -> Vec<(char, String)> {
    let bytes = selector.as_bytes();
    let mut chunks: Vec<(char, &str)> = Vec::new();
    let mut start = 0;
    let mut pending = '\0';
    let mut depth = 0usize;
    let mut quote = 0u8;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == quote && (i == 0 || bytes[i - 1] != b'\\') { quote = 0; }
        } else {
            match c {
                b'"' | b'\'' => quote = c,
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'>' | b'+' | b'~' if depth == 0 => {
                    let head = selector[start..i].trim();
                    if !head.is_empty() { chunks.push((pending, head)); }
                    pending = c as char;
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = selector[start..].trim();
    if !tail.is_empty() { chunks.push((pending, tail)); }
    let mut out: Vec<(char, String)> = Vec::new();
    for (combinator, text) in chunks {
        if text.is_empty() { continue; }
        for (n, word) in split_ws_top(text).into_iter().enumerate() {
            out.push((if n == 0 { combinator } else { ' ' }, word.to_string()));
        }
    }
    if out.is_empty() { out.push(('\0', selector.trim().to_string())); }
    out[0].0 = '\0';
    out
}

fn match_selector_list(dom: &Dom, id: NodeId, selector: &str) -> bool {
    split_top_level(selector).into_iter().any(|group| {
        let group = group.trim();
        !group.is_empty() && match_complex(dom, id, &split_complex(group))
    })
}

fn match_complex(dom: &Dom, id: NodeId, chain: &[(char, String)]) -> bool {
    if chain.is_empty() { return false; }
    if !match_compound(dom, id, &chain.last().unwrap().1) { return false; }
    let mut current = id;
    for i in (1..chain.len()).rev() {
        // The combinator on the right compound describes the step to its left.
        let combinator = chain[i].0;
        let compound = &chain[i - 1].1;
        match combinator {
            '>' => {
                let Some(p) = dom.parent_element(current) else { return false; };
                if !match_compound(dom, p, compound) { return false; }
                current = p;
            }
            '+' => {
                let Some(s) = dom.previous_element_sibling(current) else { return false; };
                if !match_compound(dom, s, compound) { return false; }
                current = s;
            }
            '~' => {
                let mut found = false;
                let mut s = dom.previous_element_sibling(current);
                while let Some(node) = s {
                    if match_compound(dom, node, compound) { found = true; current = node; break; }
                    s = dom.previous_element_sibling(node);
                }
                if !found { return false; }
            }
            _ => {
                let mut found = false;
                let mut p = dom.nodes[current].parent;
                while let Some(node) = p {
                    p = dom.nodes[node].parent;
                    if dom.is_element(node) && match_compound(dom, node, compound) {
                        found = true; current = node; break;
                    }
                }
                if !found { return false; }
            }
        }
    }
    true
}

fn read_paren(s: &str, open: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = open + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => { depth -= 1; if depth == 0 { return Some((&s[open + 1..i], i + 1)); } }
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_nth(spec: &str) -> Option<(isize, isize)> {
    // `2n+1 of .foo` — the `of` clause is handled by the caller.
    let spec = spec.split(" of ").next().unwrap_or(spec);
    let s = spec.trim().to_ascii_lowercase().replace(' ', "");
    match s.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Ok(n) = s.parse::<isize>() { return Some((0, n)); }
    let (a, b) = s.split_once('n')?;
    let a = match a { "" | "+" => 1, "-" => -1, _ => a.parse::<isize>().ok()? };
    let b = if b.is_empty() { 0 } else { b.trim_start_matches('+').parse::<isize>().ok()? };
    Some((a, b))
}

fn nth_matches(position: usize, spec: &str) -> bool {
    let Some((a, b)) = parse_nth(spec) else { return false; };
    let pos = position as isize;
    if a == 0 { pos == b } else {
        let d = pos - b;
        a != 0 && d % a == 0 && d / a >= 0
    }
}

/// `An+B [of S]` against one element, honouring the optional selector filter.
fn nth_matches_dom(dom: &Dom, id: NodeId, position: usize, of_type: bool, spec: &str) -> bool {
    if let Some((_, filter)) = spec.split_once(" of ") {
        let Some(parent) = dom.parent_element(id) else { return false; };
        let mut pos = 0;
        for child in dom.element_children(parent) {
            if of_type && dom.tag(child) != dom.tag(id) { continue; }
            if match_selector_list(dom, child, filter.trim()) {
                pos += 1;
                if child == id { return nth_matches(pos, spec); }
            }
        }
        return false;
    }
    nth_matches(position, spec)
}

fn sibling_position(dom: &Dom, id: NodeId, of_type: bool) -> (usize, usize) {
    let Some(parent) = dom.parent_element(id) else { return (0, 0); };
    let children = dom.element_children(parent);
    let tag = dom.tag(id);
    let mut position = 0;
    let mut count = 0;
    for child in children {
        let same = !of_type || dom.tag(child) == tag;
        if same { count += 1; }
        if child == id { position = count; }
    }
    (position, count)
}

fn attr_matches(dom: &Dom, id: NodeId, expr: &str) -> bool {
    let expr = expr.trim();
    let (lhs, rhs) = match expr.split_once('=') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (expr, None),
    };
    let op_len = if lhs.ends_with(['~', '|', '^', '$', '*']) { 1 } else { 0 };
    let (name, op) = if op_len == 1 { (&lhs[..lhs.len() - 1], &lhs[lhs.len() - 1..]) } else { (lhs, "") };
    let Some(value) = dom.attr(id, name)
        .or_else(|| if name.bytes().any(|b| b.is_ascii_uppercase()) {
            dom.attr(id, &name.to_ascii_lowercase())
        } else { None })
    else { return false; };
    let Some(want) = rhs else { return true; };
    let insensitive = want.ends_with(" i");
    let want = want.trim_end_matches(" i").trim_matches(['"', '\'']).trim();
    let equal = |a: &str, b: &str| if insensitive { a.eq_ignore_ascii_case(b) } else { a == b };
    match op {
        "" | "=" => equal(value, want),
        "~" => !want.is_empty() && value.split_whitespace().any(|x| equal(x, want)),
        "|" => value.split('-').any(|x| equal(x, want)),
        "^" => !want.is_empty() && value.starts_with(want),
        "$" => !want.is_empty() && value.ends_with(want),
        "*" => !want.is_empty() && value.contains(want),
        _ => false,
    }
}

/// Match a complex selector downwards from `node`, used by relative `:has()`.
fn match_down(dom: &Dom, node: NodeId, chain: &[(char, String)], at: usize) -> bool {
    if at >= chain.len() || !dom.is_element(node) || !match_compound(dom, node, &chain[at].1) {
        return false;
    }
    if at + 1 == chain.len() { return true; }
    let next = at + 1;
    match chain[next].0 {
        '>' => dom.element_children(node).into_iter().any(|c| match_down(dom, c, chain, next)),
        '+' => dom.next_element_sibling(node).is_some_and(|s| match_down(dom, s, chain, next)),
        '~' => {
            let mut s = dom.next_element_sibling(node);
            while let Some(n) = s {
                if match_down(dom, n, chain, next) { return true; }
                s = dom.next_element_sibling(n);
            }
            false
        }
        _ => {
            for c in dom.children(node) {
                if !dom.is_element(c) { continue; }
                if match_down(dom, c, chain, next) || descendants_match_down(dom, c, chain, next) {
                    return true;
                }
            }
            false
        }
    }
}

fn descendants_match_down(dom: &Dom, node: NodeId, chain: &[(char, String)], at: usize) -> bool {
    for c in dom.children(node) {
        if !dom.is_element(c) { continue; }
        if match_down(dom, c, chain, at) || descendants_match_down(dom, c, chain, at) { return true; }
    }
    false
}

fn relative_has(dom: &Dom, origin: NodeId, selector: &str) -> bool {
    for group in split_top_level(selector) {
        let group = group.trim();
        if group.is_empty() { continue; }
        let (combinator, rest) = match group.as_bytes().first() {
            Some(b'>') => ('>', &group[1..]),
            Some(b'+') => ('+', &group[1..]),
            Some(b'~') => ('~', &group[1..]),
            _ => (' ', group),
        };
        let chain = split_complex(rest.trim());
        if chain.is_empty() { continue; }
        let found = match combinator {
            '>' => dom.element_children(origin).into_iter().any(|c| {
                match_down(dom, c, &chain, 0) || descendants_match_down(dom, c, &chain, 0)
            }),
            '+' => dom.next_element_sibling(origin).is_some_and(|s| match_down(dom, s, &chain, 0)),
            '~' => {
                let mut s = dom.next_element_sibling(origin);
                let mut found = false;
                while let Some(n) = s {
                    if match_down(dom, n, &chain, 0) { found = true; break; }
                    s = dom.next_element_sibling(n);
                }
                found
            }
            _ => descendants_match_down(dom, origin, &chain, 0),
        };
        if found { return true; }
    }
    false
}

fn lang_matches(dom: &Dom, id: NodeId, wanted: &str) -> bool {
    let wanted = wanted.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    let mut current = Some(id);
    while let Some(node) = current {
        if let Some(lang) = dom.attr(node, "lang") {
            let lang = lang.to_ascii_lowercase();
            return lang == wanted || lang.starts_with(&format!("{wanted}-"));
        }
        current = dom.nodes[node].parent;
    }
    false
}

fn dir_matches(dom: &Dom, id: NodeId, wanted: &str) -> bool {
    let wanted = wanted.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    let mut current = Some(id);
    while let Some(node) = current {
        if let Some(dir) = dom.attr(node, "dir") {
            return dir.eq_ignore_ascii_case(&wanted);
        }
        current = dom.nodes[node].parent;
    }
    wanted == "ltr"
}

fn pseudo_matches(dom: &Dom, id: NodeId, name: &str, arg: Option<&str>) -> bool {
    // Pseudo-elements are never part of element matching; layout consumes
    // their declarations through `::before`/`::after` rules on the element.
    if matches!(name, "before" | "after" | "first-line" | "first-letter" | "marker"
        | "selection" | "backdrop" | "placeholder" | "cue" | "part" | "slotted")
    {
        return true;
    }
    if let Some(inner) = arg {
        match name {
            "not" => return !match_selector_list(dom, id, inner),
            "is" | "where" | "matches" => return match_selector_list(dom, id, inner),
            "has" => {
                let relative = split_top_level(inner).into_iter().map(|part| {
                    let part = part.trim();
                    part.strip_prefix(":scope").map(str::trim).unwrap_or(part)
                }).collect::<Vec<_>>().join(", ");
                return relative_has(dom, id, &relative);
            }
            "nth-child" | "nth-last-child" => {
                let (pos, count) = sibling_position(dom, id, false);
                let p = if name.ends_with("last-child") { count - pos + 1 } else { pos };
                return p > 0 && nth_matches_dom(dom, id, p, false, inner);
            }
            "nth-of-type" | "nth-last-of-type" => {
                let (pos, count) = sibling_position(dom, id, true);
                let p = if name.ends_with("last-of-type") { count - pos + 1 } else { pos };
                return p > 0 && nth_matches_dom(dom, id, p, true, inner);
            }
            "lang" => return lang_matches(dom, id, inner),
            "dir" => return dir_matches(dom, id, inner),
            "host" | "host-context" | "nth-col" | "nth-last-col" => return false,
            _ => return true,
        }
    }
    let (pos, count) = sibling_position(dom, id, false);
    let (pos_type, count_type) = sibling_position(dom, id, true);
    let tag = dom.tag(id).unwrap_or("");
    match name {
        "first-child" => pos == 1,
        "last-child" => pos == count && count > 0,
        "only-child" => count == 1,
        "first-of-type" => pos_type == 1,
        "last-of-type" => pos_type == count_type && count_type > 0,
        "only-of-type" => count_type == 1,
        "empty" => dom.children(id).is_empty(),
        "root" => dom.nodes[id].parent == Some(dom.root) || id == dom.root,
        "scope" => dom.document_element() == Some(id) || id == dom.root,
        "checked" => dom.attr(id, "checked").is_some() || dom.attr(id, "selected").is_some(),
        "disabled" => dom.attr(id, "disabled").is_some(),
        "enabled" => dom.attr(id, "disabled").is_none()
            && matches!(tag, "button" | "input" | "select" | "textarea" | "option" | "optgroup" | "fieldset"),
        "required" => dom.attr(id, "required").is_some(),
        "optional" => dom.attr(id, "required").is_none()
            && matches!(tag, "input" | "select" | "textarea"),
        "read-only" => dom.attr(id, "readonly").is_some() || dom.attr(id, "disabled").is_some(),
        "read-write" => dom.attr(id, "readonly").is_none() && dom.attr(id, "disabled").is_none()
            && matches!(tag, "input" | "textarea"),
        "placeholder-shown" => dom.attr(id, "placeholder").is_some(),
        "indeterminate" => dom.attr(id, "indeterminate").is_some(),
        "default" => dom.attr(id, "checked").is_some() || dom.attr(id, "selected").is_some(),
        "link" | "any-link" => dom.attr(id, "href").is_some(),
        "hover" | "focus" | "focus-visible" | "focus-within" | "active" | "visited"
        | "target" | "autofill" | "valid" | "invalid" | "user-invalid" => false,
        _ => false,
    }
}

fn match_compound(dom: &Dom, id: NodeId, compound: &str) -> bool {
    if !dom.is_element(id) { return false; }
    let bytes = compound.as_bytes();
    let mut end = 0;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'*')) { end += 1; }
    let tag = &compound[..end];
    if !tag.is_empty() && tag != "*"
        && !dom.tag(id).map(|t| t.eq_ignore_ascii_case(tag)).unwrap_or(false) { return false; }
    let mut i = end;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':' | b' ' | b'>' | b'+' | b'~') { i += 1; }
                let class = &compound[start..i];
                if !dom.attr(id, "class").map_or(false, |c| c.split_whitespace().any(|x| x == class)) { return false; }
            }
            b'#' => {
                i += 1;
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':' | b' ' | b'>' | b'+' | b'~') { i += 1; }
                if dom.attr(id, "id") != Some(&compound[start..i]) { return false; }
            }
            b'[' => {
                let Some(close) = compound[i..].find(']') else { return false; };
                if !attr_matches(dom, id, &compound[i + 1..i + close]) { return false; }
                i += close + 1;
            }
            b':' => {
                i += 1;
                if i < bytes.len() && bytes[i] == b':' { i += 1; } // pseudo-element
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':' | b'(' | b' ' | b'>' | b'+' | b'~') { i += 1; }
                let name = compound[start..i].to_ascii_lowercase();
                let arg = if bytes.get(i) == Some(&b'(') {
                    let Some((inner, next)) = read_paren(compound, i) else { return false; };
                    i = next;
                    Some(inner)
                } else { None };
                if !pseudo_matches(dom, id, &name, arg) { return false; }
            }
            _ => return false,
        }
    }
    true
}

pub fn specificity(sel: &str) -> (u32, u32, u32) {
    fn compound_sp(compound: &str) -> (u32, u32, u32) {
        let bytes = compound.as_bytes();
        let mut end = 0;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'*')) { end += 1; }
        let head = &compound[..end];
        let mut ids = 0;
        let mut classes = 0;
        let mut tags = if !head.is_empty() && &compound[..end] != "*" && !head.starts_with('#') { 1 } else { 0 };
        let mut i = end;
        while i < bytes.len() {
            match bytes[i] {
                b'.' | b'[' => { classes += 1; i += 1; }
                b'#' => { ids += 1; i += 1; }
                b':' => {
                    i += 1;
                    if bytes.get(i) == Some(&b':') { i += 1; }
                    let start = i;
                    while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':' | b'(' | b' ' | b'>' | b'+' | b'~') { i += 1; }
                    let name = compound[start..i].to_ascii_lowercase();
                    if bytes.get(i) == Some(&b'(') {
                        let Some((inner, next)) = read_paren(compound, i) else { break; };
                        i = next;
                        match name.as_str() {
                            "where" => {}
                            "is" | "not" | "has" | "matches" => {
                                for arg in split_top_level(inner) {
                                    let sp = specificity(arg.trim());
                                    ids = ids.max(sp.0);
                                    classes = classes.max(sp.1);
                                    tags = tags.max(sp.2);
                                }
                            }
                            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                                classes += 1;
                                if let Some((_, filter)) = inner.split_once(" of ") {
                                    let sp = specificity(filter.trim());
                                    ids += sp.0; classes += sp.1; tags += sp.2;
                                }
                            }
                            _ => classes += 1,
                        }
                    } else { classes += 1; }
                }
                _ => i += 1,
            }
        }
        (ids, classes, tags)
    }
    let mut best = (0, 0, 0);
    for group in split_top_level(sel) {
        let mut ids = 0; let mut classes = 0; let mut tags = 0;
        for (_, compound) in split_complex(group.trim()) {
            let (i, c, t) = compound_sp(&compound);
            ids += i;
            classes += c;
            tags += t;
        }
        let sp = (ids, classes, tags);
        if sp > best { best = sp; }
    }
    best
}

pub fn matches_selector(dom: &Dom, id: NodeId, selector: &str) -> bool {
    match_selector_list(dom, id, selector)
}

/// Conservative prefilter for rule lists; advanced selectors always pass.
pub fn quick_possible(
    selector: &str, tag: Option<&str>, classes: Option<&str>, id: Option<&str>,
) -> bool {
    if selector.contains(":is(") || selector.contains(":where(") || selector.contains(":not(")
        || selector.contains(":has(") || selector.contains(":nth") || selector.contains("first-of-type")
        || selector.contains("last-of-type") || selector.contains("only-child") {
        return true;
    }
    let last = selector.rsplit(|c: char| c.is_whitespace() || c == '>' || c == '+' || c == ',')
        .find(|s| !s.is_empty()).unwrap_or("");
    let head = last.split([':', '[']).next().unwrap_or("");
    if let Some(pos) = head.find('#') {
        let rest = &head[pos + 1..];
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).unwrap_or(rest.len());
        if id != Some(&rest[..end]) { return false; }
    }
    let mut rest = head;
    while let Some(pos) = rest.find('.') {
        rest = &rest[pos + 1..];
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).unwrap_or(rest.len());
        let class = &rest[..end];
        if !classes.map_or(false, |all| all.split_whitespace().any(|c| c == class)) { return false; }
        rest = &rest[end..];
    }
    let tag_end = head.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).unwrap_or(head.len());
    let tag_token = &head[..tag_end];
    if !tag_token.is_empty() && tag_token != "*" && tag != Some(tag_token) { return false; }
    true
}

fn is_important(value: &str) -> bool {
    value.trim_end().to_ascii_lowercase().ends_with("!important")
}

fn clean_value(value: &str) -> &str {
    let value = value.trim();
    let value = value.trim_end_matches(|c: char| c.is_ascii_whitespace() || c == ';');
    if is_important(value) {
        value[..value.len() - "!important".len()].trim()
    } else { value }
}

/// Cheap prefilter: the rightmost simple selector must match the element.
fn may_match(dom: &Dom, id: NodeId, selector: &str) -> bool {
    if selector.contains(":has(") || selector.contains(":is(") || selector.contains(":where(")
        || selector.contains(":not(") || selector.contains(":nth") || selector.contains('[') {
        return true;
    }
    let last = selector.rsplit(|c: char| c.is_whitespace() || c == '>' || c == '+' || c == ',' || c == '~')
        .find(|s| !s.is_empty()).unwrap_or("");
    let head = last.split([':', '[']).next().unwrap_or("");
    if head.is_empty() || head == "*" || head.contains('.') || head.contains('#') { return true; }
    if let Some(tag) = dom.tag(id) { return tag.eq_ignore_ascii_case(head); }
    true
}

/// Viewport and media environment used during cascade.
#[derive(Clone, Debug)]
pub struct StyleContext {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub media_type: String,
}
impl Default for StyleContext {
    fn default() -> Self { Self { viewport_width: 800.0, viewport_height: 600.0, media_type: "screen".into() } }
}

/// Borrowed-or-owned computed style: the first declaration that needs a
/// mutation clones the parent once, all later writes reuse that allocation.
#[derive(Debug)]
pub enum ComputedRef<'a> {
    Borrowed(&'a ComputedStyle),
    Owned(ComputedStyle),
}
impl<'a> Deref for ComputedRef<'a> {
    type Target = ComputedStyle;
    fn deref(&self) -> &ComputedStyle {
        match self { Self::Borrowed(s) => s, Self::Owned(s) => s }
    }
}
impl<'a> DerefMut for ComputedRef<'a> {
    fn deref_mut(&mut self) -> &mut ComputedStyle { self.to_mut() }
}
impl<'a> ComputedRef<'a> {
    pub fn to_mut(&mut self) -> &mut ComputedStyle {
        if let Self::Borrowed(s) = *self { *self = Self::Owned(s.clone()); }
        match self { Self::Owned(s) => s, Self::Borrowed(_) => unreachable!() }
    }
    pub fn into_owned(self) -> ComputedStyle {
        match self { Self::Borrowed(s) => s.clone(), Self::Owned(s) => s }
    }
    pub fn is_borrowed(&self) -> bool { matches!(self, Self::Borrowed(_)) }
}

fn collect_layers(sheets: &[Stylesheet]) -> Vec<String> {
    let mut layers = Vec::new();
    for sheet in sheets {
        for name in &sheet.layer_order {
            if !layers.iter().any(|l| l == name) { layers.push(name.clone()); }
        }
    }
    layers
}

fn layer_rank(rule: &Rule, layers: &[String]) -> usize {
    rule.layer.as_ref()
        .and_then(|name| layers.iter().position(|l| l == name))
        .map(|i| i + 1)
        .unwrap_or(layers.len() + 1)
}

fn feature_value(term: &str) -> Option<(&str, &str, &str)> {
    let end = term.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(term.len());
    let key = &term[..end];
    let rest = term[end..].trim_start();
    let (op, value) = if rest.starts_with(">=") { (">=", &rest[2..]) }
        else if rest.starts_with("<=") { ("<=", &rest[2..]) }
        else if let Some(v) = rest.strip_prefix('>') { (">", v) }
        else if let Some(v) = rest.strip_prefix('<') { ("<", v) }
        else if let Some(v) = rest.strip_prefix('=') { ("=", v) }
        else if let Some(v) = rest.strip_prefix(':') { (":", v) }
        else { return None; };
    Some((key, op, value.trim()))
}

fn media_term(term: &str, ctx: &StyleContext) -> bool {
    let mut t = term.trim();
    if let Some(rest) = t.strip_prefix("not ") { return !media_term(rest, ctx); }
    let ors = split_logical(t, " or ");
    if ors.len() > 1 { return ors.iter().any(|p| media_term(p, ctx)); }
    let ands = split_logical(t, " and ");
    if ands.len() > 1 { return ands.iter().all(|p| media_term(p, ctx)); }
    while t.starts_with('(') && t.ends_with(')') {
        let inner = &t[1..t.len() - 1];
        if !bracket_balanced(inner) { break; }
        t = inner.trim();
    }
    if matches!(t, "all" | "screen" | "print") { return true; }
    let Some((key, op, value)) = feature_value(t) else { return true; };
    if key == "orientation" {
        let landscape = ctx.viewport_width >= ctx.viewport_height;
        return value.eq_ignore_ascii_case("landscape") == landscape;
    }
    let horizontal = key.contains("width");
    let base = if horizontal { ctx.viewport_width } else { ctx.viewport_height };
    let Some(bound) = eval_length(value, 16.0, base) else { return true; };
    match key {
        "width" | "height" => match op { ">" => base > bound, "<" => base < bound, ">=" => base >= bound, "<=" => base <= bound, _ => (base - bound).abs() < 0.5 },
        "min-width" | "min-height" => base >= bound,
        "max-width" | "max-height" => base <= bound,
        _ => true,
    }
}

fn media_applies(condition: &str, ctx: &StyleContext) -> bool {
    let c = condition.trim();
    if c.is_empty() { return true; }
    split_top_level(c).into_iter().any(|part| media_term(part.trim(), ctx))
}

type VarMap = HashMap<String, String>;

fn resolve_value(value: &str, dom: &Dom, id: NodeId, vars: &VarMap, depth: u8) -> String {
    if depth > 16 { return value.to_string(); }
    let mut out = value.to_string();
    for _ in 0..16 {
        let Some(start) = out.find("var(") else { break; };
        let Some((inner, end)) = read_paren(&out, start + 3) else { break; };
        let mut args = split_top_level(inner).into_iter();
        let name = args.next().unwrap_or("").trim().to_ascii_lowercase();
        let fallback = args.next().map(str::trim);
        let replacement = vars.get(&name).cloned()
            .or_else(|| fallback.map(|f| resolve_value(f, dom, id, vars, depth + 1)))
            .unwrap_or_default();
        out.replace_range(start..end, &replacement);
    }
    while let Some(start) = out.find("env(") {
        let Some((_, end)) = read_paren(&out, start + 3) else { break; };
        out.replace_range(start..end, "0px");
    }
    while let Some(start) = out.find("attr(") {
        let Some((inner, end)) = read_paren(&out, start + 4) else { break; };
        let mut args = inner.split_whitespace();
        let name = args.next().unwrap_or("").trim_matches(['"', '\'']).to_ascii_lowercase();
        let unit = args.next().unwrap_or("").trim().to_ascii_lowercase();
        let raw = dom.attr(id, &name).unwrap_or("").to_string();
        let value = if matches!(unit.as_str(), "px" | "em" | "rem" | "%") && raw.parse::<f32>().is_ok() {
            format!("{raw}{unit}")
        } else { raw };
        out.replace_range(start..end, &value);
    }
    out.trim().to_string()
}

fn collect_global_vars(sheets: &[Stylesheet]) -> VarMap {
    let mut vars = VarMap::new();
    for sheet in sheets {
        for rule in &sheet.rules {
            if !matches!(rule.selector.as_str(), ":root" | "html" | "*") { continue; }
            for (k, v) in &rule.declarations {
                if k.starts_with("--") { vars.insert(k.to_ascii_lowercase(), clean_value(v).to_string()); }
            }
        }
    }
    vars
}

fn collect_vars(
    dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&ComputedStyle>,
    candidates: &[Candidate], globals: &VarMap,
) -> VarMap {
    let mut vars = globals.clone();
    let non_inherited: Vec<String> = sheets.iter().flat_map(|s| s.properties.iter())
        .filter(|p| !p.inherits).map(|p| format!("--{}", p.name.to_ascii_lowercase())).collect();
    if parent.is_some() {
        for name in &non_inherited { vars.remove(name); }
    }
    if let Some(p) = parent {
        for (k, v) in &p.custom_props {
            if !non_inherited.iter().any(|n| n.eq_ignore_ascii_case(k)) {
                vars.insert(k.clone(), v.clone());
            }
        }
    }
    for c in candidates {
        for (k, v) in &sheets[c.sheet].rules[c.rule].declarations {
            if k.starts_with("--") { vars.insert(k.to_ascii_lowercase(), clean_value(v).to_string()); }
        }
    }
    if let Some(inline) = dom.attr(id, "style") {
        for (k, v) in parse_declarations(inline) {
            if k.starts_with("--") { vars.insert(k.to_ascii_lowercase(), clean_value(&v).to_string()); }
        }
    }
    for prop in sheets.iter().flat_map(|s| s.properties.iter()) {
        vars.entry(format!("--{}", prop.name.to_ascii_lowercase())).or_insert_with(|| prop.initial.clone());
    }
    vars
}

fn logical_decls(key: &str, value: &str, style: &ComputedStyle) -> Vec<(String, String)> {
    let vertical = style.writing_mode.starts_with("vertical");
    let rtl = style.direction.eq_ignore_ascii_case("rtl");
    let (is, ie, bs, be): (&str, &str, &str, &str) = if vertical {
        ("top", "bottom", if rtl { "left" } else { "right" }, if rtl { "right" } else { "left" })
    } else {
        (if rtl { "right" } else { "left" }, if rtl { "left" } else { "right" }, "top", "bottom")
    };
    let pair = || {
        let p = split_ws_top(value);
        (p.first().copied().unwrap_or(""), p.get(1).copied().or_else(|| p.first().copied()).unwrap_or(""))
    };
    let quad = || {
        let p = split_ws_top(value);
        [p.first().copied().unwrap_or(""), p.get(1).copied().unwrap_or(""),
            p.get(2).copied().unwrap_or(""), p.get(3).copied().unwrap_or("")]
    };
    let side = |prefix: &str, s: &str, v: &str| (format!("{prefix}-{s}"), v.to_string());
    match key {
        "margin-inline" => { let (a, b) = pair(); vec![side("margin", is, a), side("margin", ie, b)] }
        "margin-block" => { let (a, b) = pair(); vec![side("margin", bs, a), side("margin", be, b)] }
        "padding-inline" => { let (a, b) = pair(); vec![side("padding", is, a), side("padding", ie, b)] }
        "padding-block" => { let (a, b) = pair(); vec![side("padding", bs, a), side("padding", be, b)] }
        "margin-inline-start" => vec![side("margin", is, value)],
        "margin-inline-end" => vec![side("margin", ie, value)],
        "margin-block-start" => vec![side("margin", bs, value)],
        "margin-block-end" => vec![side("margin", be, value)],
        "padding-inline-start" => vec![side("padding", is, value)],
        "padding-inline-end" => vec![side("padding", ie, value)],
        "padding-block-start" => vec![side("padding", bs, value)],
        "padding-block-end" => vec![side("padding", be, value)],
        "border-inline-width" => { let (a, b) = pair(); vec![side("border", is, a), side("border", ie, b)] }
        "border-block-width" => { let (a, b) = pair(); vec![side("border", bs, a), side("border", be, b)] }
        "border-inline-start-width" => vec![side("border", is, value)],
        "border-inline-end-width" => vec![side("border", ie, value)],
        "border-block-start-width" => vec![side("border", bs, value)],
        "border-block-end-width" => vec![side("border", be, value)],
        "inset" => { let [t, r, b, l] = quad(); vec![side("inset", "top", t), side("inset", "right", r), side("inset", "bottom", b), side("inset", "left", l)] }
        "inset-inline" => { let (a, b) = pair(); vec![side("inset", is, a), side("inset", ie, b)] }
        "inset-block" => { let (a, b) = pair(); vec![side("inset", bs, a), side("inset", be, b)] }
        "inset-inline-start" => vec![side("inset", is, value)],
        "inset-inline-end" => vec![side("inset", ie, value)],
        "inset-block-start" => vec![side("inset", bs, value)],
        "inset-block-end" => vec![side("inset", be, value)],
        "inline-size" => vec![(if vertical { "height" } else { "width" }.into(), value.into())],
        "block-size" => vec![(if vertical { "width" } else { "height" }.into(), value.into())],
        "min-inline-size" => vec![(if vertical { "min-height" } else { "min-width" }.into(), value.into())],
        "max-inline-size" => vec![(if vertical { "max-height" } else { "max-width" }.into(), value.into())],
        _ => vec![(key.to_string(), value.to_string())],
    }
}

#[derive(Clone, Copy)]
struct Candidate { sheet: usize, rule: usize, sp: (u32, u32, u32), layer: usize, order: usize }

fn rule_applies(dom: &Dom, id: NodeId, rule: &Rule, parent: Option<&ComputedStyle>, ctx: &StyleContext) -> bool {
    if rule.selector == "@font-face" { return false; }
    if rule.media.as_deref().is_some_and(|m| !media_applies(m, ctx)) { return false; }
    if rule.supports.as_deref().is_some_and(|s| !supports_ok(s)) { return false; }
    if let Some(c) = rule.container.as_deref() {
        let Some(width) = parent.and_then(|p| p.width) else { return false; };
        if !container_matches(c, width) { return false; }
    }
    may_match(dom, id, &rule.selector) && matches_selector(dom, id, &rule.selector)
}

fn cascade<'a>(
    dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&'a ComputedStyle>,
    _ctx: &StyleContext, candidates: &mut [Candidate], globals: &VarMap,
) -> ComputedRef<'a> {
    candidates.sort_by_key(|c| (c.layer, c.sheet, c.sp, c.order));
    let vars = collect_vars(dom, id, sheets, parent, candidates, globals);
    let mut cow: ComputedRef<'a> = match parent {
        Some(p) => ComputedRef::Borrowed(p),
        None => ComputedRef::Owned(ComputedStyle { display: Display::Block, ..ComputedStyle::default() }),
    };
    // `display` is never inherited: children start as inline before UA rules.
    if parent.is_some() && cow.display != Display::Inline {
        cow.to_mut().display = Display::Inline;
    }
    for important in [false, true] {
        for c in candidates.iter() {
            let rule = &sheets[c.sheet].rules[c.rule];
            for (k, v) in &rule.declarations {
                if is_important(v) != important { continue; }
                let key = k.trim().to_ascii_lowercase();
                if key.starts_with("--") { continue; }
                let value = resolve_value(clean_value(v), dom, id, &vars, 0);
                if value.is_empty() { continue; }
                for (pk, pv) in logical_decls(&key, &value, &cow) {
                    apply(cow.to_mut(), &pk, &pv, parent, None);
                }
            }
        }
        if let Some(inline) = dom.attr(id, "style") {
            for (k, v) in parse_declarations(inline) {
                if is_important(&v) != important { continue; }
                let key = k.to_ascii_lowercase();
                if key.starts_with("--") { continue; }
                let value = resolve_value(clean_value(&v), dom, id, &vars, 0);
                if value.is_empty() { continue; }
                for (pk, pv) in logical_decls(&key, &value, &cow) {
                    apply(cow.to_mut(), &pk, &pv, parent, Some(id));
                }
            }
        }
    }
    let tag = dom.tag(id).unwrap_or("");
    let hidden = dom.attr(id, "hidden").is_some()
        || (tag == "input" && dom.attr(id, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")))
        || matches!(tag, "head" | "style" | "script" | "title" | "meta" | "link" | "base");
    if hidden {
        if cow.display != Display::None { cow.to_mut().display = Display::None; }
    } else {
        const BLOCK: &[&str] = &[
            "div", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "header",
            "footer", "nav", "main", "section", "article", "form", "pre", "blockquote",
            "table", "tr", "hr", "body", "html", "center",
        ];
        if BLOCK.contains(&tag) && cow.display == Display::Inline { cow.to_mut().display = Display::Block; }
        if tag == "img" && cow.display == Display::Inline { cow.to_mut().display = Display::InlineBlock; }
        let font = match tag { "h1" => Some(32.0), "h2" => Some(24.0), "h3" => Some(20.0), _ => None };
        if let Some(size) = font { if cow.font_size != size { cow.to_mut().font_size = size; } }
        match tag {
            "small" => cow.to_mut().font_size *= 0.8,
            "b" | "strong" => cow.to_mut().font_weight = 700,
            "i" | "em" => cow.to_mut().font_style = "italic".into(),
            "a" => { let s = cow.to_mut(); s.color = 0xff0645ad; s.text_decoration = "underline".into(); }
            _ => {}
        }
    }
    let mut own_vars: Vec<(String, String)> = vars.into_iter().collect();
    own_vars.sort_by(|a, b| a.0.cmp(&b.0));
    let mut inherited: Vec<(String, String)> = parent.map(|p| p.custom_props.clone()).unwrap_or_default();
    inherited.sort_by(|a, b| a.0.cmp(&b.0));
    if own_vars != inherited { cow.to_mut().custom_props = own_vars; }
    cow
}

pub fn compute_with_context(
    dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&ComputedStyle>, ctx: &StyleContext,
) -> ComputedStyle {
    compute_ref_with_context(dom, id, sheets, parent, ctx).into_owned()
}

pub fn compute(dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&ComputedStyle>) -> ComputedStyle {
    compute_with_context(dom, id, sheets, parent, &StyleContext::default())
}

/// Compute without cloning the parent style unless a declaration or UA rule
/// actually changes it. Useful for the common "no matching rule" case.
pub fn compute_ref<'a>(
    dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&'a ComputedStyle>,
) -> ComputedRef<'a> {
    compute_ref_with_context(dom, id, sheets, parent, &StyleContext::default())
}

pub fn compute_ref_with_context<'a>(
    dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&'a ComputedStyle>, ctx: &StyleContext,
) -> ComputedRef<'a> {
    let layers = collect_layers(sheets);
    let globals = collect_global_vars(sheets);
    let mut candidates = Vec::new();
    for (si, sheet) in sheets.iter().enumerate() {
        for (ri, rule) in sheet.rules.iter().enumerate() {
            if !rule_applies(dom, id, rule, parent, ctx) { continue; }
            candidates.push(Candidate {
                sheet: si, rule: ri, sp: specificity(&rule.selector),
                layer: layer_rank(rule, &layers), order: rule.order,
            });
        }
    }
    cascade(dom, id, sheets, parent, ctx, &mut candidates, &globals)
}

#[derive(Clone, Copy)]
struct IndexedRule { sheet: usize, rule: usize, sp: (u32, u32, u32), layer: usize, order: usize }

fn index_key(selector: &str) -> (Option<String>, Vec<String>, Option<String>) {
    let chain = split_complex(selector);
    let compound = chain.last().map(|(_, s)| s.as_str()).unwrap_or("");
    let bytes = compound.as_bytes();
    let mut end = 0;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'*')) { end += 1; }
    let head = &compound[..end];
    let tag = if !head.is_empty() && head != "*" && !head.starts_with('#') { Some(head.to_ascii_lowercase()) } else { None };
    let mut id = None;
    let mut classes = Vec::new();
    let mut i = end;
    while i < bytes.len() {
        match bytes[i] {
            b'.' | b'#' => {
                let is_class = bytes[i] == b'.';
                i += 1;
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':' | b'(' | b' ' | b'>' | b'+' | b'~') { i += 1; }
                let token = &compound[start..i];
                if token.is_empty() { continue; }
                if is_class { classes.push(token.to_string()); } else { id = Some(token.to_string()); }
            }
            b'(' => { if let Some((_, next)) = read_paren(compound, i) { i = next; } else { break; } }
            _ => i += 1,
        }
    }
    (id, classes, tag)
}

/// Precompiled rule index. Use this when matching many nodes against a large
/// stylesheet: each lookup touches only rules whose rightmost compound can
/// match the element instead of scanning the whole sheet.
pub struct StyleResolver {
    sheets: Vec<Stylesheet>,
    entries: Vec<IndexedRule>,
    buckets: HashMap<String, Vec<usize>>,
    universal: Vec<usize>,
    generation: Cell<u32>,
    stamps: RefCell<Vec<u32>>,
    global_vars: VarMap,
    ctx: StyleContext,
}

impl StyleResolver {
    pub fn new(sheets: Vec<Stylesheet>) -> Self { Self::with_context(sheets, StyleContext::default()) }

    pub fn with_context(sheets: Vec<Stylesheet>, ctx: StyleContext) -> Self {
        let layers = collect_layers(&sheets);
        let mut entries = Vec::new();
        let mut buckets: HashMap<String, Vec<usize>> = HashMap::new();
        let mut universal = Vec::new();
        for (si, sheet) in sheets.iter().enumerate() {
            for (ri, rule) in sheet.rules.iter().enumerate() {
                if rule.selector == "@font-face" { continue; }
                let idx = entries.len();
                entries.push(IndexedRule {
                    sheet: si, rule: ri, sp: specificity(&rule.selector),
                    layer: layer_rank(rule, &layers), order: rule.order,
                });
                let (id, classes, tag) = index_key(&rule.selector);
                let mut keyed = false;
                if let Some(id) = id { buckets.entry(format!("id:{id}")).or_default().push(idx); keyed = true; }
                for class in classes { buckets.entry(format!("class:{class}")).or_default().push(idx); keyed = true; }
                if let Some(tag) = tag { buckets.entry(format!("tag:{tag}")).or_default().push(idx); keyed = true; }
                if !keyed { universal.push(idx); }
            }
        }
        let total = entries.len();
        let global_vars = collect_global_vars(&sheets);
        Self {
            sheets, entries, buckets, universal, generation: Cell::new(0),
            stamps: RefCell::new(vec![0; total]), global_vars, ctx,
        }
    }

    pub fn set_viewport(&mut self, width: f32, height: f32) {
        self.ctx.viewport_width = width;
        self.ctx.viewport_height = height;
    }

    pub fn compute(&self, dom: &Dom, id: NodeId, parent: Option<&ComputedStyle>) -> ComputedStyle {
        self.compute_ref(dom, id, parent).into_owned()
    }

    pub fn compute_ref<'a>(
        &'a self, dom: &Dom, id: NodeId, parent: Option<&'a ComputedStyle>,
    ) -> ComputedRef<'a> {
        let stamp = self.generation.get().wrapping_add(1);
        self.generation.set(stamp);
        let mut indices = Vec::new();
        let mut add = |idx: usize| {
            let mut stamps = self.stamps.borrow_mut();
            if stamps[idx] != stamp { stamps[idx] = stamp; indices.push(idx); }
        };
        if let Some(idv) = dom.attr(id, "id") {
            if let Some(v) = self.buckets.get(&format!("id:{idv}")) { for &i in v { add(i); } }
        }
        if let Some(classes) = dom.attr(id, "class") {
            for class in classes.split_whitespace() {
                if let Some(v) = self.buckets.get(&format!("class:{class}")) { for &i in v { add(i); } }
            }
        }
        if let Some(tag) = dom.tag(id) {
            if let Some(v) = self.buckets.get(&format!("tag:{}", tag.to_ascii_lowercase())) { for &i in v { add(i); } }
        }
        for &i in &self.universal { add(i); }
        drop(add);
        let mut candidates = Vec::with_capacity(indices.len());
        for idx in indices {
            let e = self.entries[idx];
            let rule = &self.sheets[e.sheet].rules[e.rule];
            if rule_applies(dom, id, rule, parent, &self.ctx) {
                candidates.push(Candidate { sheet: e.sheet, rule: e.rule, sp: e.sp, layer: e.layer, order: e.order });
            }
        }
        cascade(dom, id, &self.sheets, parent, &self.ctx, &mut candidates, &self.global_vars)
    }
}

fn apply(s: &mut ComputedStyle, key: &str, value: &str, parent: Option<&ComputedStyle>, _node: Option<NodeId>) {
    let v = value.trim();
    let em = |s: &ComputedStyle, x: f32| x * s.font_size;
    let len = |x: &str, base: f32| -> Option<f32> {
        if let Some(n) = x.strip_suffix("px") { n.parse().ok() }
        else if let Some(n) = x.strip_suffix("em") { n.parse::<f32>().ok().map(|n| n * base) }
        else if let Some(n) = x.strip_suffix("rem") { n.parse::<f32>().ok().map(|n| n * 16.0) }
        else if let Some(n) = x.strip_suffix('%') { n.parse::<f32>().ok().map(|n| n / 100.0 * base) }
        else if let Some(n) = x.strip_suffix("vw") { n.parse::<f32>().ok().map(|n| n * 12.8) }
        else if let Some(n) = x.strip_suffix("vh") { n.parse::<f32>().ok().map(|n| n * 7.2) }
        else if let Some(n) = x.strip_suffix("pt") { n.parse::<f32>().ok().map(|n| n * 1.333) }
        else { x.parse::<f32>().ok() }
    };
    let base_font = parent.map(|p| p.font_size).unwrap_or(16.0);
    // Mathematical functions (clamp/min/max/calc) use the same percent base
    // as plain lengths; fall back to the fast path for simple values.
    let clen = |x: &str, base: f32| eval_length(x, s.font_size, base).or_else(|| len(x, base));
    let edge = |x: &str, base: f32| -> Edge {
        let parts = split_ws_top(x);
        let vals: Vec<f32> = parts.iter().map(|p| clen(p, base).unwrap_or(0.0)).collect();
        match vals.len() {
            1 => Edge::all(vals[0]),
            2 => Edge { top: vals[0], right: vals[1], bottom: vals[0], left: vals[1] },
            3 => Edge { top: vals[0], right: vals[1], bottom: vals[2], left: vals[1] },
            _ => Edge { top: vals[0], right: vals[1], bottom: vals[2], left: vals[3] },
        }
    };
    match key {
        "display" => s.display = match v { "none" => Display::None, "block" => Display::Block, "inline-block" => Display::InlineBlock, "flex" => Display::Flex, _ => Display::Inline },
        "width" => s.width = clen(v, 800.0).map(|x| x.max(0.0)),
        "height" => s.height = clen(v, 600.0).map(|x| x.max(0.0)),
        "max-width" => s.max_width = clen(v, 800.0),
        "min-width" => s.min_width = clen(v, 800.0),
        "margin" => s.margin = edge(v, 800.0),
        "margin-top" => s.margin.top = clen(v, 800.0).unwrap_or(0.0),
        "margin-right" => s.margin.right = clen(v, 800.0).unwrap_or(0.0),
        "margin-bottom" => s.margin.bottom = clen(v, 800.0).unwrap_or(0.0),
        "margin-left" => s.margin.left = clen(v, 800.0).unwrap_or(0.0),
        "padding" => s.padding = edge(v, s.font_size),
        "padding-top" => s.padding.top = clen(v, s.font_size).unwrap_or(0.0),
        "padding-right" => s.padding.right = clen(v, s.font_size).unwrap_or(0.0),
        "padding-bottom" => s.padding.bottom = clen(v, s.font_size).unwrap_or(0.0),
        "padding-left" => s.padding.left = clen(v, s.font_size).unwrap_or(0.0),
        "border" | "border-width" => {
            let w = v.split_whitespace().find(|p| len(p, 1.0).is_some()).and_then(|p| len(p, 1.0)).unwrap_or(1.0);
            s.border_width = Edge::all(w);
        }
        "border-top-width" => s.border_width.top = clen(v, s.font_size).unwrap_or(0.0),
        "border-right-width" => s.border_width.right = clen(v, s.font_size).unwrap_or(0.0),
        "border-bottom-width" => s.border_width.bottom = clen(v, s.font_size).unwrap_or(0.0),
        "border-left-width" => s.border_width.left = clen(v, s.font_size).unwrap_or(0.0),
        "inset-top" => s.inset.top = clen(v, 600.0).unwrap_or(0.0),
        "inset-right" => s.inset.right = clen(v, 800.0).unwrap_or(0.0),
        "inset-bottom" => s.inset.bottom = clen(v, 600.0).unwrap_or(0.0),
        "inset-left" => s.inset.left = clen(v, 800.0).unwrap_or(0.0),
        "border-radius" => s.border_radius = clen(v, s.font_size).unwrap_or(0.0),
        "border-color" | "background-color" | "color" => {
            if let Some(c) = parse_color(v) {
                if key == "color" { s.color = c; }
                else if key == "border-color" { s.border_color = c; }
                else { s.background = c; }
            }
        }
        "background" => {
            if let Some(c) = parse_color(v) { s.background = c; }
        }
        "background-image" => s.background_image = v.to_string(),
        "font" => {
            // `font: <size>/<line-height> <family>` (the only shorthand handled here).
            let mut parts = v.split_whitespace();
            if let Some(head) = parts.next() {
                let mut bits = head.splitn(2, '/');
                let size_text = bits.next().unwrap_or("");
                let leading = bits.next();
                if let Some(size) = len(size_text, base_font) {
                    if size > 0.0 { s.font_size = size; }
                    if let Some(leading) = leading {
                        if let Ok(mult) = leading.parse::<f32>() {
                            if mult > 0.0 { s.line_height = mult * size; }
                        } else if let Some(px) = len(leading, base_font) {
                            s.line_height = px;
                        }
                    }
                }
                let family = parts.collect::<Vec<_>>().join(" ");
                if !family.is_empty() { s.font_family = family; }
            }
        }
        "font-size" => {
            if v == "smaller" { s.font_size = base_font * 0.83; }
            else if v == "larger" { s.font_size = base_font * 1.2; }
            else if let Some(x) = eval_length(v, base_font, base_font) { s.font_size = x; }
            else if let Some(x) = len(v, base_font) { s.font_size = x; }
        }
        "font-weight" => s.font_weight = if v == "bold" || v == "bolder" { 700 } else { v.parse().unwrap_or(400) },
        "font-style" => s.font_style = v.into(),
        "font-family" => s.font_family = v.trim_matches('"').split(',').next().unwrap_or("sans-serif").to_string(),
        "text-align" => s.text_align = v.into(),
        "text-decoration-style" => s.text_decoration_style = v.into(),
        "text-emphasis" => s.text_emphasis = v.into(),
        "text-decoration" => s.text_decoration = v.into(),
        "line-height" => {
            if let Ok(x) = v.parse::<f32>() { s.line_height = x * s.font_size; }
            else if let Some(x) = clen(v, base_font) { s.line_height = x; }
        }
        "opacity" => s.opacity = v.parse().unwrap_or(1.0),
        "position" => s.position = v.into(),
        "flex-direction" => s.flex_direction = v.into(),
        "justify-content" => s.justify_content = v.into(),
        "overflow" => s.overflow = v.into(),
        "writing-mode" => s.writing_mode = v.into(),
        "direction" => s.direction = v.into(),
        "unicode-bidi" => {}
        _ => {}
    }
    let _ = em;
}

fn srgb_to_linear(c: u8) -> f32 {
    let c = c as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let v = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (v * 255.0).round() as u8
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

fn hsl_to_rgb(h: f32, s: f32, l: f32, a: f32) -> u32 {
    let (h, s, l) = (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0), 1 => (x, c, 0.0), 2 => (0.0, c, x),
        3 => (0.0, x, c), 4 => (x, 0.0, c), _ => (c, 0.0, x),
    };
    rgba(
        ((r + m) * 255.0).round() as u8, ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8, (a.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn hwb_to_rgb(h: f32, w: f32, b: f32, a: f32) -> u32 {
    let base = hsl_to_rgb(h, 1.0, 0.5, 255.0);
    let conv = |c: u8| -> u8 {
        ((c as f32 / 255.0 * (1.0 - w - b) + w).clamp(0.0, 1.0) * 255.0).round() as u8
    };
    rgba(conv(((base >> 16) & 0xff) as u8), conv(((base >> 8) & 0xff) as u8),
        conv((base & 0xff) as u8), (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn oklab_to_linear(l: f32, a: f32, b: f32) -> [f32; 3] {
    let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m_ = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s_ = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_,
    ]
}

fn linear_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;
    let (l, m, s) = (l.cbrt(), m.cbrt(), s.cbrt());
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

fn lab_to_linear(l: f32, a: f32, b: f32) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let eps = 216.0 / 24389.0;
    let kappa = 24389.0 / 27.0;
    let solve = |f: f32| if f * f * f > eps { f * f * f } else { (f - 16.0 / 116.0) / kappa };
    let y = if l > 8.0 { fy * fy * fy } else { l / kappa };
    let x = solve(fx) * 0.96422;
    let z = solve(fz) * 0.82521;
    [
        3.1338561 * x - 1.6168667 * y - 0.4906146 * z,
        -0.9787684 * x + 1.9161415 * y + 0.0334540 * z,
        0.0719453 * x - 0.2289914 * y + 1.4052427 * z,
    ]
}

fn linear_to_lab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let x = (0.4360747 * r + 0.3850649 * g + 0.1430804 * b) / 0.96422;
    let y = 0.2225045 * r + 0.7168786 * g + 0.0606169 * b;
    let z = (0.0139322 * r + 0.0971045 * g + 0.7141733 * b) / 0.82521;
    let eps = 216.0 / 24389.0;
    let kappa = 24389.0 / 27.0;
    let f = |t: f32| if t > eps { t.cbrt() } else { (kappa * t + 16.0) / 116.0 };
    let (fx, fy, fz) = (f(x), f(y), f(z));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn color_to_space(color: u32, space: &str) -> Option<[f32; 3]> {
    let r = srgb_to_linear(((color >> 16) & 0xff) as u8);
    let g = srgb_to_linear(((color >> 8) & 0xff) as u8);
    let b = srgb_to_linear((color & 0xff) as u8);
    Some(match space {
        "srgb" => [
            linear_to_srgb(r) as f32 / 255.0,
            linear_to_srgb(g) as f32 / 255.0,
            linear_to_srgb(b) as f32 / 255.0,
        ],
        "srgb-linear" => [r, g, b],
        "oklab" => linear_to_oklab(r, g, b),
        "oklch" => {
            let [l, a, b] = linear_to_oklab(r, g, b);
            [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
        }
        "lab" => linear_to_lab(r, g, b),
        "lch" => {
            let [l, a, b] = linear_to_lab(r, g, b);
            [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
        }
        "hsl" => {
            let (r8, g8, b8) = (((color >> 16) & 0xff) as u8, ((color >> 8) & 0xff) as u8, (color & 0xff) as u8);
            let (max, min) = (r8.max(g8).max(b8) as f32 / 255.0, r8.min(g8).min(b8) as f32 / 255.0);
            let l = (max + min) / 2.0;
            let d = max - min;
            let h = if d == 0.0 { 0.0 } else if max == r8 as f32 / 255.0 {
                ((g8 as f32 - b8 as f32) / 255.0 / d).rem_euclid(6.0) * 60.0
            } else if max == g8 as f32 / 255.0 {
                ((b8 as f32 - r8 as f32) / 255.0 / d + 2.0) * 60.0
            } else {
                ((r8 as f32 - g8 as f32) / 255.0 / d + 4.0) * 60.0
            };
            [h, if l >= 1.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) }, l]
        }
        _ => return None,
    })
}

fn space_to_color(space: &str, v: [f32; 3], alpha: u8) -> Option<u32> {
    let a = match alpha { 255 => 255, _ => alpha };
    if space == "srgb" {
        return Some(rgba(
            (v[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (v[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (v[2].clamp(0.0, 1.0) * 255.0).round() as u8, a,
        ));
    }
    let linear = match space {
        "srgb-linear" => v,
        "oklab" => oklab_to_linear(v[0], v[1], v[2]),
        "oklch" => {
            let h = v[2].to_radians();
            oklab_to_linear(v[0], v[1] * h.cos(), v[1] * h.sin())
        }
        "lab" => lab_to_linear(v[0], v[1], v[2]),
        "lch" => {
            let h = v[2].to_radians();
            lab_to_linear(v[0], v[1] * h.cos(), v[1] * h.sin())
        }
        "hsl" => {
            let c = hsl_to_rgb(v[0], v[1], v[2], a as f32 / 255.0);
            return Some(c);
        }
        _ => return None,
    };
    Some(rgba(linear_to_srgb(linear[0]), linear_to_srgb(linear[1]), linear_to_srgb(linear[2]), a))
}

pub fn parse_color(v: &str) -> Option<u32> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(inner) = v.strip_prefix("color-mix(").and_then(|s| s.strip_suffix(')')) {
        let mut parts = split_args(inner).into_iter().map(str::trim);
        let space = parts.next()?;
        if !space.starts_with("in ") { return None; }
        let space = space[3..].trim().to_ascii_lowercase();
        let (ca, wa) = parse_mix_component(parts.next()?)?;
        let (cb, wb) = parse_mix_component(parts.next()?)?;
        let (wa, wb) = match (wa, wb) {
            (Some(a), Some(b)) if a + b > 0.0 => (a, b),
            (Some(a), None) => (a, 100.0 - a),
            (None, Some(b)) => (100.0 - b, b),
            _ => (50.0, 50.0),
        };
        let total = wa + wb;
        if total <= 0.0 { return None; }
        let (wa, wb) = (wa / total, wb / total);
        let sa = color_to_space(ca, &space)?;
        let sb = color_to_space(cb, &space)?;
        let mixed = [
            sa[0] * wa + sb[0] * wb,
            sa[1] * wa + sb[1] * wb,
            sa[2] * wa + sb[2] * wb,
        ];
        let alpha = (((ca >> 24) & 0xff) as f32 * wa + ((cb >> 24) & 0xff) as f32 * wb)
            .round() as u8;
        return space_to_color(&space, mixed, alpha);
    }
    if let Some(hex) = v.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = hex[0..1].parse::<u8>().ok()? * 17;
                let g = hex[1..2].parse::<u8>().ok()? * 17;
                let b = hex[2..3].parse::<u8>().ok()? * 17;
                Some(0xff00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32)
            }
            6 | 8 => {
                let n = u32::from_str_radix(hex, 16).ok()?;
                if hex.len() == 6 { Some(0xff00_0000 | n) } else { Some(n) }
            }
            _ => None,
        };
    }
    if let Some(rest) = v.strip_prefix("rgb(").and_then(|r| r.strip_suffix(')')) {
        if rest.contains(',') {
            let p: Vec<f32> = rest.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            if p.len() >= 3 {
                let a = p.get(3).copied().unwrap_or(255.0);
                let a = if rest.contains('%') && p.len() > 3 { a / 100.0 * 255.0 } else { a };
                return Some(((a.round() as u32).clamp(0, 255) << 24)
                    | ((p[0].round() as u32).clamp(0, 255) << 16)
                    | ((p[1].round() as u32).clamp(0, 255) << 8)
                    | (p[2].round() as u32).clamp(0, 255));
            }
        } else {
            // Modern space-separated syntax: `rgb(255 0 0 / 50%)`.
            let tokens: Vec<&str> = rest.split(|c: char| c.is_whitespace() || c == '/')
                .filter(|t| !t.is_empty()).collect();
            if tokens.len() >= 3 {
                let p: Vec<f32> = tokens.iter().filter_map(|t| t.trim_end_matches('%').parse().ok()).collect();
                if p.len() >= 3 {
                    let a = p.get(3).copied().unwrap_or(255.0);
                    let a = if tokens.get(3).map_or(false, |t| t.ends_with('%')) { a / 100.0 * 255.0 } else { a };
                    return Some(((a.round() as u32).clamp(0, 255) << 24)
                        | ((p[0].round() as u32).clamp(0, 255) << 16)
                        | ((p[1].round() as u32).clamp(0, 255) << 8)
                        | (p[2].round() as u32).clamp(0, 255));
                }
            }
        }
    }
    // hsl()/hsla() and hwb(), modern slash and legacy comma syntax.
    if let Some(inner) = v.strip_prefix("hsl(").and_then(|s| s.strip_suffix(')'))
        .or_else(|| v.strip_prefix("hsla(").and_then(|s| s.strip_suffix(')')))
    {
        let tokens: Vec<&str> = inner.split(|c: char| c.is_whitespace() || c == '/' || c == ',')
            .filter(|t| !t.is_empty()).collect();
        if tokens.len() >= 3 {
            let h = tokens[0].trim_end_matches("deg").parse::<f32>().ok()?;
            let s = if tokens[1].ends_with('%') { tokens[1].trim_end_matches('%').parse::<f32>().ok()? / 100.0 } else { tokens[1].parse().ok()? };
            let l = if tokens[2].ends_with('%') { tokens[2].trim_end_matches('%').parse::<f32>().ok()? / 100.0 } else { tokens[2].parse().ok()? };
            let a = match tokens.get(3) {
                Some(t) if t.ends_with('%') => t.trim_end_matches('%').parse::<f32>().ok()? / 100.0,
                Some(t) => t.parse().ok()?,
                None => 1.0,
            };
            return Some(hsl_to_rgb(h, s, l, a));
        }
    }
    if let Some(inner) = v.strip_prefix("hwb(").and_then(|s| s.strip_suffix(')')) {
        let tokens: Vec<&str> = inner.split(|c: char| c.is_whitespace() || c == '/' || c == ',')
            .filter(|t| !t.is_empty()).collect();
        if tokens.len() >= 3 {
            let h = tokens[0].trim_end_matches("deg").parse::<f32>().ok()?;
            let w = tokens[1].trim_end_matches('%').parse::<f32>().ok()? / 100.0;
            let b = tokens[2].trim_end_matches('%').parse::<f32>().ok()? / 100.0;
            let a = match tokens.get(3) {
                Some(t) if t.ends_with('%') => t.trim_end_matches('%').parse::<f32>().ok()? / 100.0,
                Some(t) => t.parse().ok()?,
                None => 1.0,
            };
            return Some(hwb_to_rgb(h, w, b, a));
        }
    }
    // oklab()/oklch()/lab()/lch() and color(srgb|display-p3 ...).
    for (prefix, space) in [("oklab(", "oklab"), ("oklch(", "oklch"), ("lab(", "lab"), ("lch(", "lch")] {
        if let Some(inner) = v.strip_prefix(prefix).and_then(|s| s.strip_suffix(')')) {
            let tokens: Vec<&str> = inner.split(|c: char| c.is_whitespace() || c == '/' || c == ',')
                .filter(|t| !t.is_empty()).collect();
            let num = |t: &str| -> Option<f32> {
                t.trim_end_matches("deg").trim_end_matches('%').trim_end_matches("grad").parse::<f32>().ok()
            };
            if tokens.len() >= 3 {
                let mut vals = [0.0f32; 3];
                for (i, t) in tokens.iter().take(3).enumerate() {
                    vals[i] = num(t)?;
                    if space == "lab" || space == "lch" {
                        if i == 0 && t.ends_with('%') { vals[i] *= 100.0; }
                    } else if i > 0 && t.ends_with('%') { vals[i] /= 100.0; }
                }
                let alpha = match tokens.get(3) {
                    Some(t) if t.ends_with('%') => t.trim_end_matches('%').parse::<f32>().ok()? / 100.0,
                    Some(t) => t.parse().ok()?,
                    None => 1.0,
                };
                return space_to_color(space, vals, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
    }
    if let Some(inner) = v.strip_prefix("color(").and_then(|s| s.strip_suffix(')')) {
        let mut tokens = inner.split(|c: char| c.is_whitespace() || c == '/' || c == ',')
            .filter(|t| !t.is_empty());
        let space = tokens.next()?.to_ascii_lowercase();
        let vals: Vec<f32> = tokens.filter_map(|t| t.trim_end_matches('%').parse::<f32>().ok()).collect();
        if vals.len() >= 3 {
            let alpha = vals.get(3).copied().unwrap_or(1.0);
            let encoded: Vec<f32> = vals[..3].iter().map(|v| v.clamp(0.0, 1.0)).collect();
            if space == "srgb" {
                return Some(rgba((encoded[0] * 255.0).round() as u8, (encoded[1] * 255.0).round() as u8,
                    (encoded[2] * 255.0).round() as u8, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8));
            }
            if space == "display-p3" || space == "p3" {
                let r = encoded[0]; let g = encoded[1]; let b = encoded[2];
                let lr = 1.2249401 * r - 0.2249401 * g;
                let lg = -0.0420569 * r + 1.0420569 * g;
                let lb = -0.0196376 * r - 0.0786361 * g + 1.0982737 * b;
                return Some(rgba(linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb),
                    (alpha.clamp(0.0, 1.0) * 255.0).round() as u8));
            }
        }
    }
    let named = match v.as_str() {
        "black" => 0xff00_0000, "white" => 0xffff_ffff, "red" => 0xffff_0000, "green" => 0xff00_8000,
        "blue" => 0xff00_00ff, "yellow" => 0xffff_ff00, "gray" | "grey" => 0xff80_8080,
        "lightgray" | "lightgrey" => 0xffd3_d3d3, "darkgray" => 0xffa9_a9a9, "silver" => 0xffc0_c0c0,
        "transparent" => 0, "orange" => 0xffff_a500, "purple" => 0xff80_0080, "pink" => 0xffff_c0cb,
        "navy" => 0xff00_0080, "teal" => 0xff00_8080, "aqua" | "cyan" => 0xff00_ffff, _ => return None,
    };
    Some(named)
}

fn parse_mix_component(part: &str) -> Option<(u32, Option<f32>)> {
    let (color, weight) = match part.rsplit_once(char::is_whitespace) {
        Some((color, weight)) if weight.ends_with('%') => (color.trim(), weight.trim_end_matches('%').parse::<f32>().ok()),
        _ => (part.trim(), None),
    };
    Some((parse_color(color)?, weight))
}

/// Evaluate a CSS length expression: calc/min/max/clamp with px, em, rem,
/// %, vw and vh units. `percent_base` is the containing block dimension.
/// Split on whitespace that is not inside a function call.
fn split_ws_top(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote = 0u8;
    let mut start = 0usize;
    for (i, c) in bytes.iter().copied().enumerate() {
        if quote != 0 {
            if c == quote && (i == 0 || bytes[i - 1] != b'\\') { quote = 0; }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            _ if c.is_ascii_whitespace() && depth == 0 => {
                if i > start { out.push(&input[start..i]); }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < bytes.len() { out.push(&input[start..]); }
    out
}

fn split_args(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut begin = 0usize;
    for (i, c) in input.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => { out.push(&input[begin..i]); begin = i + 1; }
            _ => {}
        }
    }
    out.push(&input[begin..]);
    out
}

pub fn eval_length(value: &str, font_base: f32, percent_base: f32) -> Option<f32> {
    fn parse_expr(s: &str, pos: &mut usize, font: f32, pct: f32) -> Option<f32> {
        let mut value = parse_term(s, pos, font, pct)?;
        loop {
            while *pos < s.len() && s.as_bytes()[*pos].is_ascii_whitespace() { *pos += 1; }
            let Some(op) = s.as_bytes().get(*pos).copied() else { break; };
            if op != b'+' && op != b'-' { break; }
            *pos += 1;
            let rhs = parse_term(s, pos, font, pct)?;
            value = if op == b'+' { value + rhs } else { value - rhs };
        }
        Some(value)
    }

    fn parse_term(s: &str, pos: &mut usize, font: f32, pct: f32) -> Option<f32> {
        let mut value = parse_factor(s, pos, font, pct)?;
        loop {
            while *pos < s.len() && s.as_bytes()[*pos].is_ascii_whitespace() { *pos += 1; }
            let Some(op) = s.as_bytes().get(*pos).copied() else { break; };
            if op != b'*' && op != b'/' { break; }
            *pos += 1;
            let rhs = parse_factor(s, pos, font, pct)?;
            value = if op == b'*' { value * rhs } else { value / rhs.max(0.0001) };
        }
        Some(value)
    }

    fn parse_factor(s: &str, pos: &mut usize, font: f32, pct: f32) -> Option<f32> {
        while *pos < s.len() && s.as_bytes()[*pos].is_ascii_whitespace() { *pos += 1; }
        if s.as_bytes().get(*pos) == Some(&b'-') {
            *pos += 1;
            return parse_factor(s, pos, font, pct).map(|v| -v);
        }
        if s.as_bytes().get(*pos) == Some(&b'+') {
            *pos += 1;
        }
        for name in [
            "calc", "min", "max", "clamp", "round", "mod", "rem",
            "abs", "sign", "sin", "cos", "tan",
        ] {
            if s[*pos..].starts_with(name) && s.as_bytes().get(*pos + name.len()) == Some(&b'(') {
                let begin = *pos + name.len() + 1;
                let mut depth = 1usize;
                let mut end = begin;
                while end < s.len() && depth > 0 {
                    match s.as_bytes()[end] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    end += 1;
                }
                if depth > 0 { return None; }
                let inner = &s[begin..end - 1];
                *pos = end;
                let parts: Vec<f32> = split_args(inner)
                    .into_iter()
                    .filter_map(|p| eval_length(p.trim(), font, pct)).collect();
                return match name {
                    "calc" => parts.first().copied(),
                    "min" => Some(parts.into_iter().fold(f32::MAX, f32::min)),
                    "max" => Some(parts.into_iter().fold(f32::MIN, f32::max)),
                    "clamp" if parts.len() >= 3 => Some(parts[1].clamp(parts[0], parts[2])),
                    "abs" => parts.first().map(|v| v.abs()),
                    "sign" => parts.first().map(|v| if *v > 0.0 { 1.0 } else if *v < 0.0 { -1.0 } else { 0.0 }),
                    "mod" if parts.len() >= 2 => {
                        let (a, b) = (parts[0], parts[1]);
                        if b.abs() < 0.0001 { None } else { Some(a - b * (a / b).floor()) }
                    }
                    "rem" if parts.len() >= 2 => {
                        let (a, b) = (parts[0], parts[1]);
                        if b.abs() < 0.0001 { None } else { Some(a - b * (a / b).trunc()) }
                    }
                    "round" if parts.len() >= 2 => {
                        let (value, step) = if parts.len() >= 3 { (parts[1], parts[2]) } else { (parts[0], parts[1]) };
                        if step.abs() < 0.0001 { None } else { Some((value / step).round() * step) }
                    }
                    "sin" | "cos" | "tan" => parts.first().map(|v| {
                        let rad = v.to_radians();
                        match name { "sin" => rad.sin(), "cos" => rad.cos(), _ => rad.tan() }
                    }),
                    _ => None,
                };
            }
        }
        if s.as_bytes().get(*pos) == Some(&b'(') {
            *pos += 1;
            let value = parse_expr(s, pos, font, pct)?;
            if s.as_bytes().get(*pos) != Some(&b')') { return None; }
            *pos += 1;
            return Some(value);
        }
        let start = *pos;
        while *pos < s.len() {
            let c = s.as_bytes()[*pos];
            if c.is_ascii_whitespace() || matches!(c, b'+' | b'-' | b'*' | b'/' | b')' | b',') { break; }
            *pos += 1;
        }
        let token = &s[start..*pos];
        if token.is_empty() { return None; }
        if let Some(inner) = token.strip_prefix("calc(").and_then(|v| v.strip_suffix(')')) {
            return eval_length(inner, font, pct);
        }
        for name in ["min", "max", "clamp"] {
            if let Some(inner) = token.strip_prefix(&format!("{name}(")).and_then(|v| v.strip_suffix(')')) {
                let parts: Vec<f32> = split_args(inner)
                    .into_iter().filter_map(|p| eval_length(p.trim(), font, pct)).collect();
                if parts.is_empty() { return None; }
                return match name {
                    "min" => Some(parts.into_iter().fold(f32::MAX, f32::min)),
                    "max" => Some(parts.into_iter().fold(f32::MIN, f32::max)),
                    _ if parts.len() >= 3 => Some(parts[1].clamp(parts[0], parts[2])),
                    _ => None,
                };
            }
        }
        let (number, unit) = match token.find(|c: char| c.is_alphabetic() || c == '%') {
            Some(i) => (&token[..i], &token[i..]),
            None => (token, ""),
        };
        let n = number.parse::<f32>().ok()?;
        Some(match unit {
            "" | "px" => n,
            "em" => n * font,
            "rem" => n * 16.0,
            "%" => n / 100.0 * pct,
            "vh" => n * 7.2,
            "vw" => n * 12.8,
            "deg" | "grad" => n,
            _ => return None,
        })
    }

    let mut pos = 0;
    let value = parse_expr(value, &mut pos, font_base, percent_base)?;
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_math_functions() {
        assert_eq!(eval_length("calc(mod(100px, 30px) + 180px)", 16.0, 800.0), Some(190.0));
        assert_eq!(eval_length("clamp(10px, calc(2 * 20px), 100px)", 16.0, 800.0), Some(40.0));
    }

    #[test]
    fn math_functions_round_mod_trig() {
        assert_eq!(eval_length("abs(-12px)", 16.0, 100.0), Some(12.0));
        assert_eq!(eval_length("sign(-3)", 16.0, 100.0), Some(-1.0));
        assert_eq!(eval_length("mod(10px, 3px)", 16.0, 100.0), Some(1.0));
        assert_eq!(eval_length("rem(10px, 3px)", 16.0, 100.0), Some(1.0));
        assert_eq!(eval_length("round(10px, 3px)", 16.0, 100.0), Some(9.0));
        let sine = eval_length("sin(30deg)", 16.0, 100.0).unwrap();
        assert!((sine - 0.5).abs() < 0.01);
        let cosine = eval_length("cos(60deg)", 16.0, 100.0).unwrap();
        assert!((cosine - 0.5).abs() < 0.01);
    }

    #[test]
    fn registered_property_is_collected() {
        let sheet = parse("@property --brand{syntax:'<color>';inherits:false;initial-value:#ff0000}");
        assert_eq!(sheet.properties.len(), 1);
        assert_eq!(sheet.properties[0].name, "brand");
        assert_eq!(sheet.properties[0].initial, "#ff0000");
        assert!(!sheet.properties[0].inherits);
        assert!(sheet.rules.is_empty());
    }

    #[test]
    fn supports_and_layers_and_important() {
        let sheets = vec![parse(
            "@supports (color: red){div{color:#ff0000}}\
             @supports (unknown-prop: x){div{color:#0000ff}}\
             @layer base{div{background:#00ff00}}\
             @layer theme{div{background:#0000ff}}\
             div{color:#000000}",
        )];
        let dom = ferrum_html::parse("<html><body><div>x</div></body></html>");
        let id = dom.query_selector("div").unwrap();
        let style = compute(&dom, id, &sheets, None);
        assert_eq!(style.color, 0xff00_0000);
        assert_eq!(style.background, 0xff00_00ff, "later layer should win");

        let important = vec![parse("div{color:#ff0000!important}#x{color:#0000ff}")];
        let dom = ferrum_html::parse("<div id='x'>x</div>");
        let id = dom.by_id("x").unwrap();
        let style = compute(&dom, id, &important, None);
        assert_eq!(style.color, 0xffff_0000, "!important should beat id specificity");
    }

    #[test]
    fn nested_rules_are_flattened() {
        let sheet = parse(".card{color:red;&:hover{color:blue}& > .child{padding:4px}}");
        let selectors: Vec<&str> = sheet.rules.iter().map(|r| r.selector.as_str()).collect();
        assert!(selectors.contains(&".card"), "{selectors:?}");
        assert!(selectors.contains(&".card:hover"), "{selectors:?}");
        assert!(selectors.contains(&".card > .child"), "{selectors:?}");
    }

    #[test]
    fn container_condition_is_recorded() {
        let sheet = parse("@container (min-width: 400px){.x{color:red}}");
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(sheet.rules[0].container.as_deref(), Some("(min-width: 400px)"));
    }

    #[test]
    fn font_size_accepts_clamp() {
        let dom = ferrum_html::parse("<div style='font-size:clamp(12px, 24px, 20px)'>x</div>");
        let id = dom.query_selector("div").unwrap();
        let style = compute(&dom, id, &[], None);
        assert_eq!(style.font_size, 20.0);
    }

    #[test]
    fn math_functions() {
        assert_eq!(eval_length("calc(100% - 20px)", 16.0, 200.0), Some(180.0));
        assert_eq!(eval_length("min(340px, 50%)", 16.0, 800.0), Some(340.0));
        assert_eq!(eval_length("max(100px, 40%)", 16.0, 800.0), Some(320.0));
        assert_eq!(eval_length("clamp(10px, 50%, 100px)", 16.0, 400.0), Some(100.0));
        assert_eq!(eval_length("2em", 16.0, 800.0), Some(32.0));
    }

    #[test]
    fn cascade() {
        let dom = ferrum_html::parse("<html><body><div id='a' class='x y'>hello</div></body></html>");
        let sheets = vec![parse("#a { color: #ff0000; width: 100px; padding: 4px 8px; } .x { color: blue; }")];
        let id = dom.by_id("a").unwrap();
        let s = compute(&dom, id, &sheets, None);
        assert_eq!(s.color, 0xffff_0000);
        assert_eq!(s.width, Some(100.0));
        assert_eq!(s.padding.left, 8.0);
        assert_eq!(s.padding.top, 4.0);
        assert_eq!(s.display, Display::Block);
    }
    #[test]
    fn inheritance() {
        let dom = ferrum_html::parse("<div style='font-size:20px;color:green'><span>x</span></div>");
        let div = dom.query_selector("div").unwrap();
        let span = dom.query_selector("span").unwrap();
        let p = compute(&dom, div, &[], None);
        assert_eq!(p.font_size, 20.0);
        let c = compute(&dom, span, &[], Some(&p));
        assert_eq!(c.font_size, 20.0);
        assert_eq!(c.color, 0xff00_8000);
        assert_eq!(c.display, Display::Inline);
    }
}
