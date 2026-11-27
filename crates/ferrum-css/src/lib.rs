//! CSS parser, selector matching and cascade (a practical subset of CSS 2.1 + basics).

use ferrum_html::{Dom, NodeId};

#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub keyframes: Vec<Keyframes>,
    pub layer_order: Vec<String>,
    pub properties: Vec<CustomProperty>,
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
    let condition = condition.trim();
    let (negate, inner) = if let Some(rest) = condition.strip_prefix("not ") { (true, rest.trim()) } else { (false, condition) };
    let inner = inner.trim_matches(|c| c == '(' || c == ')');
    let Some((property, value)) = inner.split_once(':') else { return negate; };
    let property = property.trim().to_ascii_lowercase();
    const KNOWN: &[&str] = &[
        "color", "background", "background-color", "background-image", "border", "border-color",
        "border-width", "border-radius", "display", "width", "height", "max-width", "min-width",
        "margin", "padding", "font", "font-size", "font-weight", "font-family", "opacity",
        "transform", "filter", "animation", "transition", "flex", "grid", "gap", "overflow",
        "position", "z-index", "text-align", "object-fit", "image-rendering",
    ];
    let ok = KNOWN.contains(&property.as_str()) && !value.trim().is_empty();
    if negate { !ok } else { ok }
}

/// Evaluate a basic `@container` condition against a known inline size.
/// Supports named containers, `width`/`min-width`/`max-width` and `and`/`or`.
/// Conditions that cannot be resolved are ignored rather than dropped.
pub fn container_matches(condition: &str, width: f32) -> bool {
    let condition = condition.trim();
    let Some(open) = condition.find('(') else { return true; };
    let condition = &condition[open..];
    for (op, all) in [(" or ", false), (" and ", true)] {
        if split_logical(condition, op).len() > 1 {
            let parts = split_logical(condition, op);
            let test = |p: &str| container_term(p, width);
            return if all { parts.iter().all(|p| test(p)) } else { parts.iter().any(|p| test(p)) };
        }
    }
    container_term(condition, width)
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
        term = term[1..term.len() - 1].trim();
    }
    let Some((key, value)) = term.split_once(':') else { return true; };
    let key = key.trim();
    let Some(bound) = eval_length(value.trim(), 16.0, width) else { return true; };
    let ok = match key {
        "min-width" => width >= bound,
        "max-width" => width <= bound,
        "width" => (width - bound).abs() < 0.5,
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
    let Some(value) = dom.attr(id, name) else { return false; };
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

fn pseudo_matches(dom: &Dom, id: NodeId, name: &str, arg: Option<&str>) -> bool {
    if let Some(inner) = arg {
        match name {
            "not" => return !match_selector_list(dom, id, inner),
            "is" | "where" | "matches" => return match_selector_list(dom, id, inner),
            "has" => return split_top_level(inner).into_iter().any(|part| {
                let part = part.trim();
                if let Some(rest) = part.strip_prefix('>') {
                    return dom.element_children(id).iter().any(|&c| match_selector_list(dom, c, rest.trim()));
                }
                if let Some(rest) = part.strip_prefix('+') {
                    return dom.next_element_sibling(id)
                        .map_or(false, |s| match_selector_list(dom, s, rest.trim()));
                }
                if let Some(rest) = part.strip_prefix('~') {
                    let mut s = dom.next_element_sibling(id);
                    while let Some(node) = s {
                        if match_selector_list(dom, node, rest.trim()) { return true; }
                        s = dom.next_element_sibling(node);
                    }
                    return false;
                }
                dom.query_selector_all(part).into_iter()
                    .any(|c| c != id && dom.is_ancestor(id, c))
            }),
            "nth-child" | "nth-last-child" => {
                let (pos, count) = sibling_position(dom, id, false);
                let p = if name.ends_with("last-child") { count - pos + 1 } else { pos };
                return p > 0 && nth_matches(p, inner);
            }
            "nth-of-type" | "nth-last-of-type" => {
                let (pos, count) = sibling_position(dom, id, true);
                let p = if name.ends_with("last-of-type") { count - pos + 1 } else { pos };
                return p > 0 && nth_matches(p, inner);
            }
            _ => return true,
        }
    }
    let (pos, count) = sibling_position(dom, id, false);
    let (pos_type, count_type) = sibling_position(dom, id, true);
    match name {
        "first-child" => pos == 1,
        "last-child" => pos == count && count > 0,
        "only-child" => count == 1,
        "first-of-type" => pos_type == 1,
        "last-of-type" => pos_type == count_type && count_type > 0,
        "only-of-type" => count_type == 1,
        "empty" => dom.nodes[id].children.is_empty(),
        "root" => dom.nodes[id].parent == Some(dom.root) || id == dom.root,
        "checked" => dom.attr(id, "checked").is_some(),
        "disabled" => dom.attr(id, "disabled").is_some(),
        "enabled" => dom.attr(id, "disabled").is_none(),
        _ => true,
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

pub fn compute(dom: &Dom, id: NodeId, sheets: &[Stylesheet], parent: Option<&ComputedStyle>) -> ComputedStyle {
    let mut style = parent.cloned().unwrap_or_default();
    // `display` is never inherited.
    style.display = if parent.is_none() { Display::Block } else { Display::Inline };
    let mut layers: Vec<String> = Vec::new();
    for sheet in sheets {
        for name in &sheet.layer_order {
            if !layers.iter().any(|l| l == name) { layers.push(name.clone()); }
        }
    }
    let layer_rank = |rule: &Rule| -> usize {
        rule.layer.as_ref()
            .and_then(|name| layers.iter().position(|l| l == name))
            .map(|i| i + 1)
            .unwrap_or(layers.len() + 1)
    };
    let mut candidates: Vec<(usize, (u32, u32, u32), &Rule)> = Vec::new();
    for (si, sheet) in sheets.iter().enumerate() {
        for rule in &sheet.rules {
            if !may_match(dom, id, &rule.selector) { continue; }
            if let Some(condition) = &rule.container {
                if let Some(width) = parent.and_then(|p| p.width) {
                    if !container_matches(condition, width) { continue; }
                }
            }
            if matches_selector(dom, id, &rule.selector) {
                candidates.push((si, specificity(&rule.selector), rule));
            }
        }
    }
    candidates.sort_by_key(|(si, sp, r)| (layer_rank(r), *si, *sp, r.order));
    for important in [false, true] {
        for (_, _, rule) in &candidates {
            for (k, v) in &rule.declarations {
                if is_important(v) != important { continue; }
                apply(&mut style, k, clean_value(v), parent, None);
            }
        }
        if let Some(inline) = dom.attr(id, "style") {
            for (k, v) in parse_declarations(inline) {
                if is_important(&v) != important { continue; }
                apply(&mut style, &k, clean_value(&v), parent, Some(id));
            }
        }
    }
    if dom.attr(id, "hidden").is_some() { style.display = Display::None; }
    if dom.tag(id) == Some("input")
        && dom.attr(id, "type").is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
    { style.display = Display::None; }
    if matches!(dom.tag(id), Some("head" | "style" | "script" | "title" | "meta" | "link" | "base")) {
        style.display = Display::None;
    }
    if let Some(tag) = dom.tag(id) {
        const BLOCK: &[&str] = &[
            "div", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "header",
            "footer", "nav", "main", "section", "article", "form", "pre", "blockquote",
            "table", "tr", "hr", "body", "html", "center",
        ];
        if BLOCK.contains(&tag) && style.display == Display::Inline { style.display = Display::Block; }
        if tag == "img" && style.display == Display::Inline { style.display = Display::InlineBlock; }
        match tag {
            "h1" => style.font_size = 32.0,
            "h2" => style.font_size = 24.0,
            "h3" => style.font_size = 20.0,
            "small" => style.font_size *= 0.8,
            "b" | "strong" => style.font_weight = 700,
            "i" | "em" => style.font_style = "italic".into(),
            "a" => { style.color = 0xff0645ad; style.text_decoration = "underline".into(); },
            _ => {}
        }
    }
    style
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
        _ => {}
    }
    let _ = em;
}

pub fn parse_color(v: &str) -> Option<u32> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(inner) = v.strip_prefix("color-mix(").and_then(|s| s.strip_suffix(')')) {
        let mut parts = split_args(inner).into_iter().map(str::trim);
        let space = parts.next()?;
        if !space.starts_with("in ") { return None; }
        let linear = space[3..].trim() == "srgb-linear";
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
        let mix = |shift: u32| {
            let a = ((ca >> shift) & 0xff) as f32;
            let b = ((cb >> shift) & 0xff) as f32;
            let channel = if linear {
                let lin = |c: f32| { let c = c / 255.0; if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) } };
                let gamma = |c: f32| if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
                (gamma(lin(a) * wa + lin(b) * wb) * 255.0).round() as u32
            } else {
                (a * wa + b * wb).round() as u32
            };
            channel.min(255) << shift
        };
        return Some(0xff00_0000 | mix(16) | mix(8) | mix(0));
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
