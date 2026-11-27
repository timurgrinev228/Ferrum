//! Box model layout: block stacking, inline text flow, inline-block objects,
//! line breaking, text alignment and simple list markers.

use ferrum_css::{ComputedStyle, Display, Edge, Stylesheet, compute, parse_color};
use std::collections::HashMap;
use ferrum_html::{Dom, NodeId};
use std::ops::Range;

#[derive(Clone, Debug)]
pub struct Box {
    pub node: Option<NodeId>,
    pub x: f32, pub y: f32, pub width: f32, pub height: f32,
    pub style: ComputedStyle,
    pub children: Vec<usize>,
    pub runs: Vec<usize>,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub text: String,
    pub x: f32, pub y: f32,
    pub width: f32, pub height: f32,
    pub style: ComputedStyle,
    pub node: NodeId,
}

pub struct Layout {
    pub boxes: Vec<Box>,
    pub runs: Vec<Run>,
    pub width: f32,
    pub height: f32,
}

/// Width of a text run in pixels. Uses the same font metrics as the rasteriser.
pub fn measure(text: &str, font_size: f32) -> f32 {
    ferrum_render::measure_text(text, font_size, false)
}

/// Styled variant of [`measure`], used for bold runs and wrapping.
pub fn measure_styled(text: &str, font_size: f32, bold: bool) -> f32 {
    ferrum_render::measure_text(text, font_size, bold)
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
        let resolved = resolve_vars(v, vars);
        let color = parse_color(resolved.trim());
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

fn child_style(dom: &Dom, sheets: &[Stylesheet], node: NodeId, parent: &ComputedStyle) -> ComputedStyle {
    let mut style = compute(dom, node, sheets, Some(parent));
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
    reset_if_inherited(&mut style.text_decoration, &parent.text_decoration, "none".into());
    let decls = declarations(dom, sheets, node);
    apply_vars(&mut style, &decls, &css_variables(sheets));
    style
}

/// All declarations that apply to a node, in source order (sheets then inline).
fn declarations(dom: &Dom, sheets: &[Stylesheet], node: NodeId) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for sheet in sheets {
        for rule in &sheet.rules {
            if dom.matches(node, &rule.selector) { out.extend(rule.declarations.iter().cloned()); }
        }
    }
    if let Some(inline) = dom.attr(node, "style") {
        out.extend(ferrum_css::parse_declarations_public(inline));
    }
    out
}

/// Lengths declared in CSS, resolved with this element's font size. `ferrum-css`
/// resolves `em` against a fixed 800px for width-like properties, so re-read
/// the declaration for layout geometry.
fn declared_len(dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str, font_size: f32) -> Option<f32> {
    for (k, v) in declarations(dom, sheets, node).into_iter().rev() {
        if k != key { continue; }
        let v = v.trim();
        if let Some(inner) = v.strip_prefix("min(").and_then(|s| s.strip_suffix(')')) {
            if let Some(first) = inner.split(',').next() {
                let first = first.trim();
                if let Some(n) = first.strip_suffix("px") {
                    if let Ok(x) = n.trim().parse::<f32>() { return Some(x); }
                }
            }
        }
        if let Some(n) = v.strip_suffix("em").or_else(|| v.strip_suffix("rem")) {
            if let Ok(x) = n.trim().parse::<f32>() { return Some(x * font_size); }
        }
        if let Some(n) = v.strip_suffix("px") {
            if let Ok(x) = n.trim().parse::<f32>() { return Some(x); }
        }
        if let Some(n) = v.strip_suffix("vh") {
            if let Ok(x) = n.trim().parse::<f32>() { return Some(x * 7.2); }
        }
        if let Ok(x) = v.parse::<f32>() { return Some(x); }
    }
    None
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

fn line_height(style: &ComputedStyle) -> f32 {
    let fs = style.font_size.max(1.0);
    let declared = if style.line_height > 0.0 && style.line_height <= 4.0 {
        style.line_height * fs
    } else {
        style.line_height.max(fs * 1.2)
    };
    declared.max(ferrum_render::font_line_height(fs)).max(fs * 1.1)
}

pub fn layout(dom: &Dom, sheets: &[Stylesheet], viewport_width: f32) -> Layout {
    let mut l = Layout { boxes: Vec::new(), runs: Vec::new(), width: viewport_width, height: 0.0 };
    let root = dom.document_element().unwrap_or(dom.root);
    let style = compute(dom, root, sheets, None);
    let idx = l.push_box(Box { node: Some(root), x: 0.0, y: 0.0, width: viewport_width, height: 0.0, style, children: Vec::new(), runs: Vec::new() });
    let avail = viewport_width - l.boxes[idx].style.margin.horizontal() - l.boxes[idx].style.padding.horizontal();
    let (children_h, _) = layout_children(&mut l, dom, sheets, root, 8.0, 8.0, avail, idx, None);
    let root_box_h = children_h + l.boxes[idx].style.padding.vertical() + l.boxes[idx].style.border_width.vertical();
    l.boxes[idx].height = root_box_h;
    l.height = root_box_h + 16.0;
    l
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
        boxes: Range<usize>,
        runs: Range<usize>,
    },
}

#[derive(Clone, Debug)]
struct LineItem {
    item: InlineItem,
    x_offset: f32,
    advance: f32,
}

#[derive(Clone, Debug)]
struct Line {
    items: Vec<LineItem>,
    width: f32,
    height: f32,
}

fn layout_children(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], parent: NodeId,
    start_x: f32, start_y: f32, available: f32, parent_idx: usize,
    list_prefix: Option<String>,
) -> (f32, f32) {
    let pstyle = l.boxes[parent_idx].style.clone();
    let inner_y = start_y + pstyle.padding.top + pstyle.border_width.top;
    let mut y = inner_y;
    let x = start_x + pstyle.padding.left + pstyle.border_width.left;
    let content_width = (available - pstyle.padding.horizontal() - pstyle.border_width.horizontal()).max(1.0);
    let mut inline_buf: Vec<InlineItem> = Vec::new();

    if let Some(prefix) = list_prefix {
        inline_buf.push(InlineItem::Text { node: parent, text: prefix, style: pstyle.clone() });
    }

    let flush_inline = |l: &mut Layout, buf: &mut Vec<InlineItem>, y: &mut f32| {
        if buf.is_empty() { return; }
        let lines = wrap_inline(buf, content_width);
        let align = pstyle.text_align.trim().to_ascii_lowercase();
        for line in lines {
            let offset = match align.as_str() {
                "center" => ((content_width - line.width) * 0.5).max(0.0),
                "right" | "end" => (content_width - line.width).max(0.0),
                _ => 0.0,
            };
            let mut cursor = x + offset;
            for li in line.items {
                match li.item {
                    InlineItem::Text { node, text, style } => {
                        let w = measure_styled(&text, style.font_size, style.font_weight >= 600);
                        let th = line_height(&style);
                        let ry = *y + (line.height - th) * 0.5 + (th - style.font_size) * 0.75;
                        let idx = l.runs.len();
                        l.runs.push(Run { text, x: cursor + li.x_offset, y: ry, width: w, height: th, style, node });
                        l.boxes[parent_idx].runs.push(idx);
                    }
                    InlineItem::Block { box_idx, style, width, height, x: ox, y: oy, boxes, runs } => {
                        let bx = cursor + li.x_offset;
                        let by = *y + (line.height - height) * 0.5 + style.margin.top;
                        let dx = bx - ox;
                        let dy = by - oy;
                        l.boxes[box_idx].x = bx;
                        l.boxes[box_idx].y = by;
                        l.boxes[box_idx].width = width;
                        l.boxes[box_idx].height = height;
                        for i in boxes { l.boxes[i].x += dx; l.boxes[i].y += dy; }
                        for i in runs { l.runs[i].x += dx; l.runs[i].y += dy; }
                    }
                    InlineItem::Break => {}
                }
                cursor += li.advance;
            }
            *y += line.height.max(1.0);
        }
        buf.clear();
    };

    let children: Vec<NodeId> = dom.nodes[parent].children.clone();
    for child in children {
        match &dom.nodes[child].kind {
            ferrum_html::NodeKind::Text(text) => {
                let collapsed = collapse_ws(text);
                if !collapsed.is_empty() {
                    inline_buf.push(InlineItem::Text { node: child, text: collapsed, style: pstyle.clone() });
                }
            }
            ferrum_html::NodeKind::Element { tag, .. } => {
                let style = child_style(dom, sheets, child, &pstyle);
                if style.display == Display::None { continue; }
                if matches!(style.display, Display::Inline | Display::InlineBlock) {
                    collect_inline(l, dom, sheets, child, &pstyle, &mut inline_buf, content_width);
                    continue;
                }
                flush_inline(l, &mut inline_buf, &mut y);

                let mut style = style;
                let tag = tag.clone();
                let is_list = tag == "ul" || tag == "ol";
                if is_list { style.padding.left += 24.0; }
                let prefix = if tag == "li" && matches!(dom.tag(parent), Some("ul" | "ol")) {
                    Some(list_marker(dom, parent, child, dom.tag(parent) == Some("ol")))
                } else { None };
                if tag == "li" { style.padding.left += 18.0; }

                let declared_width = declared_len(dom, sheets, child, "width", style.font_size);
                let declared_max = declared_len(dom, sheets, child, "max-width", style.font_size);
                let max_width = declared_max.or(style.max_width).unwrap_or(f32::MAX);
                let mut box_width = style.width.or(declared_width)
                    .unwrap_or(content_width - style.margin.horizontal())
                    .min(max_width)
                    .max(style.min_width.unwrap_or(0.0))
                    .max(1.0);
                let (auto_left, auto_right) = auto_margins(dom, sheets, child);
                let free = (content_width - box_width - style.margin.horizontal()).max(0.0);
                let margin_left = if auto_left { free * 0.5 } else { style.margin.left };
                if auto_left && auto_right && box_width >= content_width {
                    box_width = content_width.max(1.0);
                }
                let mut box_x = x + margin_left;
                if pstyle.display == Display::Flex && pstyle.justify_content.trim() == "center" {
                    box_x = x + (content_width - box_width).max(0.0) * 0.5;
                }
                let box_y = y + style.margin.top;

                // A cheap soft shadow: one translucent box behind elevated cards.
                let shadow = if (style.background >> 24) != 0 && style.border_radius > 0.0 {
                    let mut shadow_style = ComputedStyle::default();
                    shadow_style.display = Display::None;
                    shadow_style.background = 0x3300_0000;
                    Some(l.push_box(Box {
                        node: None, x: box_x + 3.0, y: box_y + 4.0,
                        width: box_width, height: 0.0,
                        style: shadow_style, children: Vec::new(), runs: Vec::new(),
                    }))
                } else { None };

                let idx = l.push_box(Box {
                    node: Some(child), x: box_x, y: box_y, width: box_width, height: 0.0,
                    style: style.clone(), children: Vec::new(), runs: Vec::new(),
                });
                l.boxes[parent_idx].children.push(idx);
                let (h, _) = layout_children(l, dom, sheets, child, box_x, box_y, box_width, idx, prefix);
                let declared_height = declared_len(dom, sheets, child, "height", style.font_size);
                let final_h = style.height.or(declared_height)
                    .unwrap_or(h + style.padding.vertical() + style.border_width.vertical())
                    .max(1.0);
                l.boxes[idx].height = final_h;
                if let Some(s) = shadow {
                    l.boxes[s].width = box_width;
                    l.boxes[s].height = final_h;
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
                    let steps = 4.0f32;
                    let step = radius / steps;
                    for i in 0..4 {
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
                                style: cover, children: Vec::new(), runs: Vec::new(),
                            });
                        }
                    }
                }
                y += final_h + style.margin.vertical();
            }
            _ => {}
        }
    }
    flush_inline(l, &mut inline_buf, &mut y);
    (y - inner_y, x)
}

fn list_marker(dom: &Dom, parent: NodeId, child: NodeId, ordered: bool) -> String {
    let mut n = 1usize;
    for &sibling in &dom.nodes[parent].children {
        if sibling == child { break; }
        if dom.tag(sibling) == Some("li") { n += 1; }
    }
    if ordered { format!("{n}. ") } else { "• ".into() }
}

fn collect_inline(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId,
    inherited: &ComputedStyle, items: &mut Vec<InlineItem>, available: f32,
) {
    match &dom.nodes[node].kind {
        ferrum_html::NodeKind::Text(text) => {
            let collapsed = collapse_ws(text);
            if !collapsed.is_empty() {
                items.push(InlineItem::Text { node, text: collapsed, style: inherited.clone() });
            }
        }
        ferrum_html::NodeKind::Element { tag, .. } => {
            if tag == "br" { items.push(InlineItem::Break); return; }
            let style = child_style(dom, sheets, node, inherited);
            if style.display == Display::None { return; }
            if style.display == Display::Inline && dom.tag(node) != Some("img") {
                let children = dom.nodes[node].children.clone();
                for child in children { collect_inline(l, dom, sheets, child, &style, items, available); }
                return;
            }
            let (w, h) = atomic_size(dom, sheets, node, &style, available);
            let idx = l.push_box(Box {
                node: Some(node), x: 0.0, y: 0.0, width: w, height: h,
                style: style.clone(), children: Vec::new(), runs: Vec::new(),
            });
            let run_start = l.runs.len();
            let box_start = l.boxes.len();
            if dom.tag(node) != Some("img") {
                let (child_h, _) = layout_children(l, dom, sheets, node, 0.0, 0.0, w, idx, None);
                let inner = child_h + style.padding.vertical() + style.border_width.vertical();
                l.boxes[idx].height = h.max(inner);
            }
            items.push(InlineItem::Block {
                box_idx: idx, style: style.clone(), width: w,
                height: l.boxes[idx].height, x: 0.0, y: 0.0,
                boxes: box_start..l.boxes.len(), runs: run_start..l.runs.len(),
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
    let w = percent(dom.attr(node, "width"), available)
        .or_else(|| percent(css_width.as_deref(), available))
        .or(declared_w)
        .or(style.width)
        .or_else(|| attr_dim("width"))
        .unwrap_or_else(|| measure_styled(&dom.text_content(node), style.font_size, style.font_weight >= 600)
            + style.padding.horizontal());
    let h = style.height.or_else(|| attr_dim("height"))
        .unwrap_or_else(|| line_height(style) + style.padding.vertical());
    (w.max(1.0), h.max(1.0))
}

fn wrap_inline(items: &[InlineItem], max_width: f32) -> Vec<Line> {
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

    for item in items {
        match item {
            InlineItem::Break => finish(&mut lines, &mut current, &mut width, &mut height),
            InlineItem::Text { node, text, style } => {
                let bold = style.font_weight >= 600;
                let lh = line_height(style);
                for token in split_words(text) {
                    let w = measure_styled(&token, style.font_size, bold);
                    let space = token.trim().is_empty();
                    if space && current.is_empty() { continue; }
                    if width + w > max_width && !current.is_empty() {
                        finish(&mut lines, &mut current, &mut width, &mut height);
                        if space { continue; }
                    }
                    if w <= max_width {
                        width += w;
                        height = height.max(lh);
                        current.push(LineItem {
                            item: InlineItem::Text { node: *node, text: token, style: style.clone() },
                            x_offset: 0.0, advance: w,
                        });
                        continue;
                    }
                    // A word wider than the line: break it at character boundaries.
                    let mut chunk = String::new();
                    for ch in token.chars() {
                        let cw = measure_styled(&ch.to_string(), style.font_size, bold);
                        let cchunk = measure_styled(&chunk, style.font_size, bold);
                        if !chunk.is_empty() && width + cchunk + cw > max_width {
                            let part = std::mem::take(&mut chunk);
                            let pw = measure_styled(&part, style.font_size, bold);
                            current.push(LineItem {
                                item: InlineItem::Text { node: *node, text: part, style: style.clone() },
                                x_offset: 0.0, advance: pw,
                            });
                            finish(&mut lines, &mut current, &mut width, &mut height);
                        }
                        chunk.push(ch);
                    }
                    if !chunk.is_empty() {
                        let cw = measure_styled(&chunk, style.font_size, bold);
                        width += cw;
                        height = height.max(lh);
                        current.push(LineItem {
                            item: InlineItem::Text { node: *node, text: chunk, style: style.clone() },
                            x_offset: 0.0, advance: cw,
                        });
                    }
                }
            }
            InlineItem::Block { style, width: w, height: h, .. } => {
                let advance = w + style.margin.horizontal();
                if width + advance > max_width && !current.is_empty() {
                    finish(&mut lines, &mut current, &mut width, &mut height);
                }
                width += advance;
                height = height.max(*h + style.margin.vertical());
                current.push(LineItem {
                    item: item.clone(), x_offset: style.margin.left, advance,
                });
            }
        }
    }
    if !current.is_empty() { finish(&mut lines, &mut current, &mut width, &mut height); }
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

fn split_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c == ' ' {
            if !cur.is_empty() { out.push(std::mem::take(&mut cur)); }
            out.push(" ".into());
        } else { cur.push(c); }
    }
    if !cur.is_empty() { out.push(cur); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_texts(l: &Layout) -> Vec<&str> { l.runs.iter().map(|r| r.text.as_str()).collect() }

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
            .map(|(node, text, style)| InlineItem::Text { node, text, style })
            .collect();
        let lines = wrap_inline(&text_items, 40.0);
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
        let img = l.boxes.iter().find(|b| dom.tag(b.node.unwrap_or(usize::MAX)) == Some("img"))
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
            .find(|(_, n)| matches!(&n.kind, ferrum_html::NodeKind::Element { tag, .. } if tag == "body"))
            .map(|(i, _)| i).unwrap();
        let computed = ferrum_css::compute(&dom, body, &sheets, None);
        assert_eq!(computed.font_size, 16.0);
        assert!((computed.line_height - 25.6).abs() < 0.5, "leading: {}", computed.line_height);
        assert!(computed.font_family.contains("sans-serif"));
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
