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
fn style_text(dom: &Dom, sheets: &[Stylesheet], node: NodeId, style: &ComputedStyle, text: String) -> String {
    let text = transform_text(dom, sheets, node, text);
    let spacing = declared_len(dom, sheets, node, "letter-spacing", style.font_size).unwrap_or(0.0);
    if spacing <= 0.0 { return text; }
    let thin = measure_styled("\u{2009}", style.font_size, false).max(0.5);
    let count = (spacing / thin).round().max(1.0) as usize;
    let sep = "\u{2009}".repeat(count);
    text.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(&sep)
}

fn declared_string(dom: &Dom, sheets: &[Stylesheet], node: NodeId, key: &str) -> Option<String> {
    declarations(dom, sheets, node).into_iter().rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.trim().to_ascii_lowercase())
}

fn table_rows(dom: &Dom, node: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    for &child in &dom.nodes[node].children {
        match dom.tag(child) {
            Some("tr") => rows.push(child),
            Some("thead" | "tbody" | "tfoot") => rows.extend(table_rows(dom, child)),
            _ => {}
        }
    }
    rows
}

fn row_cells(dom: &Dom, row: NodeId) -> Vec<NodeId> {
    dom.nodes[row].children.iter().copied()
        .filter(|&c| matches!(dom.tag(c), Some("td" | "th")))
        .collect()
}

fn layout_table(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId,
    style: &ComputedStyle, x: f32, y: f32, width: f32, parent_idx: usize,
) -> f32 {
    let rows = table_rows(dom, node);
    let cols = rows.iter().map(|r| row_cells(dom, *r).len()).max().unwrap_or(1).max(1);
    let mut desired = vec![0.0f32; cols];
    for row in &rows {
        for (i, cell) in row_cells(dom, *row).into_iter().enumerate() {
            if i >= cols { break; }
            let cs = child_style(dom, sheets, cell, style);
            let text = collapse_ws(&dom.text_content(cell));
            let intrinsic = measure_styled(&text, cs.font_size, cs.font_weight >= 600)
                + cs.padding.horizontal() + cs.border_width.horizontal() + 12.0;
            let declared = declared_len(dom, sheets, cell, "width", cs.font_size).or(cs.width)
                .unwrap_or(intrinsic);
            desired[i] = desired[i].max(declared.max(intrinsic));
        }
    }
    let total: f32 = desired.iter().sum();
    let table_w = width.max(1.0);
    if total > table_w && total > 0.0 {
        let scale = table_w / total;
        for col in &mut desired { *col *= scale; }
    } else if total < table_w {
        let extra = (table_w - total) / cols as f32;
        for col in &mut desired { *col += extra; }
    }

    let collapsed = declared_string(dom, sheets, node, "border-collapse").as_deref() == Some("collapse");
    let border_color = {
        let c = style.border_color;
        if (c >> 24) == 0 { 0xffb0_b0b0 } else { c }
    };
    let mut cy = y;
    for row in &rows {
        let cells = row_cells(dom, *row);
        let mut cell_x = x;
        let mut row_h = 0.0f32;
        let mut placed: Vec<(usize, ComputedStyle, f32, f32)> = Vec::new();
        for (i, &cell) in cells.iter().enumerate() {
            let cw = desired.get(i).copied().unwrap_or(table_w / cols as f32);
            let mut cs = child_style(dom, sheets, cell, style);
            if dom.tag(cell) == Some("th") {
                cs.font_weight = cs.font_weight.max(700);
                if cs.text_align == "start" { cs.text_align = "center".into(); }
            }
            if collapsed { cs.border_width = Edge::default(); }
            let idx = l.push_box(Box {
                node: Some(cell), x: cell_x, y: cy, width: cw, height: 0.0,
                style: cs.clone(), children: Vec::new(), runs: Vec::new(),
            });
            l.boxes[parent_idx].children.push(idx);
            let (content_h, _) = layout_children(l, dom, sheets, cell, cell_x, cy, cw, idx, None);
            let declared_h = declared_len(dom, sheets, cell, "height", cs.font_size).or(cs.height);
            let h = declared_h.unwrap_or(content_h + cs.padding.vertical() + cs.border_width.vertical())
                .max(line_height(&cs));
            row_h = row_h.max(h);
            placed.push((idx, cs, cw, cell_x));
            cell_x += cw;
        }
        if row_h <= 0.0 { continue; }
        for (idx, _, _, _) in &placed { l.boxes[*idx].height = row_h; }
        if collapsed {
            // One shared horizontal rule plus thin vertical column separators.
            let mut line = ComputedStyle::default();
            line.display = Display::None;
            line.background = border_color;
            l.push_box(Box {
                node: None, x, y: cy + row_h - 1.0, width: table_w, height: 1.0,
                style: line.clone(), children: Vec::new(), runs: Vec::new(),
            });
            for ci in 1..cols {
                let vx = x + desired.iter().take(ci).sum::<f32>();
                l.push_box(Box {
                    node: None, x: vx, y: cy, width: 1.0, height: row_h,
                    style: line.clone(), children: Vec::new(), runs: Vec::new(),
                });
            }
        }
        cy += row_h;
    }
    cy - y
}

fn is_control(tag: Option<&str>) -> bool {
    matches!(tag, Some("input" | "button" | "textarea" | "select"))
}

fn control_text(dom: &Dom, sheets: &[Stylesheet], node: NodeId) -> (String, bool) {
    let tag = dom.tag(node);
    if tag == Some("textarea") {
        return (transform_text(dom, sheets, node, dom.text_content(node).trim().to_string()), false);
    }
    if tag == Some("button") || tag == Some("select") {
        return (transform_text(dom, sheets, node, collapse_ws(&dom.text_content(node))), false);
    }
    if let Some(value) = dom.attr(node, "value") {
        if !value.is_empty() { return (transform_text(dom, sheets, node, value.to_string()), false); }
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
    let w = css_pct.or(declared_w).unwrap_or_else(|| match tag {
        Some("textarea") => 220.0,
        Some("button") | Some("select") => measure_styled(&text, fs, style.font_weight >= 600) + pad_h + border,
        _ => dom.attr(node, "size").and_then(|v| v.parse::<f32>().ok())
            .map(|n| n * fs * 0.62 + pad_h + border)
            .unwrap_or(160.0),
    });
    let declared_h = declared_len(dom, sheets, node, "height", fs).or(style.height);
    let h = declared_h.unwrap_or_else(|| if tag == Some("textarea") { 88.0 } else { lh + pad_v + border });
    (w.max(1.0).min(available.max(1.0)), h.max(1.0))
}

/// Push a control box plus its value/placeholder text. Returns the box index
/// and the range of runs created, so inline placement can shift them together.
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
        style: cs.clone(), children: Vec::new(), runs: Vec::new(),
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

struct FlexItem {
    idx: usize,
    w: f32,
    h: f32,
    boxes: Range<usize>,
    runs: Range<usize>,
    grow: f32,
}

fn layout_flex_children(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], parent: NodeId,
    start_x: f32, start_y: f32, available: f32, parent_idx: usize,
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
    for child in dom.nodes[parent].children.clone() {
        let box_start = l.boxes.len();
        let run_start = l.runs.len();
        match &dom.nodes[child].kind {
            ferrum_html::NodeKind::Text(text) => {
                let text = style_text(dom, sheets, parent, &pstyle, collapse_ws(text));
                if text.is_empty() { continue; }
                let w = measure_styled(&text, pstyle.font_size, pstyle.font_weight >= 600);
                let lh = line_height(&pstyle);
                let idx = l.push_box(Box {
                    node: None, x: 0.0, y: 0.0, width: w, height: lh,
                    style: pstyle.clone(), children: Vec::new(), runs: Vec::new(),
                });
                let ri = l.runs.len();
                l.runs.push(Run {
                    text: text.clone(), x: 0.0, y: (lh - pstyle.font_size) * 0.75,
                    width: w, height: lh, style: pstyle.clone(), node: child,
                });
                l.boxes[idx].runs.push(ri);
                items.push(FlexItem {
                    idx, w, h: lh, boxes: (box_start + 1)..l.boxes.len(),
                    runs: run_start..l.runs.len(), grow: 0.0,
                });
            }
            ferrum_html::NodeKind::Element { tag, .. } => {
                let style = child_style(dom, sheets, child, &pstyle);
                if style.display == Display::None { continue; }
                let tag = tag.clone();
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
                        style: style.clone(), children: Vec::new(), runs: Vec::new(),
                    });
                    let (content_h, _) = layout_children(l, dom, sheets, child, 0.0, 0.0, w, idx, None);
                    let declared_h = declared_len(dom, sheets, child, "height", style.font_size).or(style.height);
                    let h = declared_h.unwrap_or(content_h + style.padding.vertical() + style.border_width.vertical())
                        .max(1.0);
                    l.boxes[idx].height = h;
                    (w, h, idx)
                };
                items.push(FlexItem {
                    idx, w, h, boxes: (box_start + 1)..l.boxes.len(),
                    runs: run_start..l.runs.len(), grow,
                });
            }
            _ => {}
        }
    }

    let n = items.len();
    if n == 0 { return (0.0, x); }
    let mut main_total: f32 = items.iter()
        .fold(0.0, |acc, i| acc + if column { i.h } else { i.w });
    main_total += gap * (n - 1) as f32;
    let parent_height = l.boxes[parent_idx].style.height
        .or_else(|| declared_len(dom, sheets, parent, "height", pstyle.font_size));
    let container_main = if column { parent_height.unwrap_or(main_total).max(main_total) } else { content_width };
    let container_cross = if column { content_width } else {
        parent_height.unwrap_or_else(|| items.iter().map(|i| i.h).fold(0.0, f32::max))
    };
    let free = (container_main - main_total).max(0.0);
    let grow_sum: f32 = items.iter().map(|i| i.grow).sum();
    let (lead, between) = if grow_sum > 0.0 {
        (0.0, gap)
    } else {
        match justify.as_str() {
            "center" => (free * 0.5, gap),
            "flex-end" | "end" | "right" => (free, gap),
            "space-between" => (0.0, gap + if n > 1 { free / (n - 1) as f32 } else { 0.0 }),
            "space-around" => (free / (2.0 * n as f32), gap + free / n as f32),
            _ => (0.0, gap),
        }
    };

    let mut cursor = (if column { inner_y } else { x }) + lead;
    for item in &items {
        let extra = if grow_sum > 0.0 { free * item.grow / grow_sum } else { 0.0 };
        let item_main = (if column { item.h } else { item.w }) + extra;
        let item_cross = if column { item.w } else { item.h };
        let cross_offset = if align == "center" {
            (container_cross - item_cross) * 0.5
        } else { 0.0 };
        let stretch = align != "center" && align != "flex-start" && align != "start";
        let bx = if column { x + cross_offset.max(0.0) } else { cursor };
        let by = if column { cursor } else { inner_y + cross_offset.max(0.0) };
        l.boxes[item.idx].x = bx;
        l.boxes[item.idx].y = by;
        if column {
            if stretch { l.boxes[item.idx].width = content_width; }
            l.boxes[item.idx].height = item_main;
        } else {
            l.boxes[item.idx].width = item_main;
            if stretch { l.boxes[item.idx].height = container_cross; }
        }
        for i in item.boxes.clone() { l.boxes[i].x += bx; l.boxes[i].y += by; }
        for i in item.runs.clone() { l.runs[i].x += bx; l.runs[i].y += by; }
        cursor += item_main + between;
    }

    let consumed = if column { cursor - inner_y } else { container_cross };
    (consumed, x)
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
    if pstyle.display == Display::Flex {
        return layout_flex_children(l, dom, sheets, parent, start_x, start_y, available, parent_idx);
    }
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
                let collapsed = style_text(dom, sheets, parent, &pstyle, collapse_ws(text));
                if !collapsed.is_empty() {
                    inline_buf.push(InlineItem::Text { node: child, text: collapsed, style: pstyle.clone() });
                }
            }
            ferrum_html::NodeKind::Element { tag, .. } => {
                let style = child_style(dom, sheets, child, &pstyle);
                if style.display == Display::None { continue; }
                if matches!(style.display, Display::Inline | Display::InlineBlock) {
                    collect_inline(l, dom, sheets, child, &pstyle, &mut inline_buf, content_width, child);
                    continue;
                }
                flush_inline(l, &mut inline_buf, &mut y);

                let mut style = style;
                let tag = tag.clone();
                let is_list = tag == "ul" || tag == "ol";
                if is_list { style.padding.left += 24.0; }
                let prefix = if tag == "li" && matches!(dom.tag(parent), Some("ul" | "ol")) {
                    let kind = declared_string(dom, sheets, parent, "list-style-type").unwrap_or_default();
                    Some(list_marker(dom, parent, child, dom.tag(parent) == Some("ol"), &kind))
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
                let position_kind = declared_string(dom, sheets, child, "position").unwrap_or_default();
                let absolute = position_kind == "absolute";
                let offset_left = declared_len(dom, sheets, child, "left", style.font_size);
                let offset_right = declared_len(dom, sheets, child, "right", style.font_size);
                let offset_top = declared_len(dom, sheets, child, "top", style.font_size);
                let offset_bottom = declared_len(dom, sheets, child, "bottom", style.font_size);
                let (rel_dx, rel_dy) = if position_kind == "relative" {
                    (offset_left.unwrap_or(0.0) - offset_right.unwrap_or(0.0),
                     offset_top.unwrap_or(0.0) - offset_bottom.unwrap_or(0.0))
                } else { (0.0, 0.0) };
                let box_x = if absolute { x + offset_left.unwrap_or(0.0) } else { x + margin_left };
                let box_y = if absolute { y + offset_top.unwrap_or(0.0) } else { y + style.margin.top };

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
                        style: style.clone(), children: Vec::new(), runs: Vec::new(),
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
                let runs_before = l.runs.len();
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
                                style: cover, children: Vec::new(), runs: Vec::new(),
                            });
                        }
                    }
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
    flush_inline(l, &mut inline_buf, &mut y);
    (y - inner_y, x)
}

fn list_marker(dom: &Dom, parent: NodeId, child: NodeId, ordered: bool, kind: &str) -> String {
    let mut n = 1usize;
    for &sibling in &dom.nodes[parent].children {
        if sibling == child { break; }
        if dom.tag(sibling) == Some("li") { n += 1; }
    }
    if ordered {
        match kind {
            "lower-alpha" | "lower-latin" => format!("{}. ", alpha_marker(n, false)),
            "upper-alpha" | "upper-latin" => format!("{}. ", alpha_marker(n, true)),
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

fn collect_inline(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], node: NodeId,
    inherited: &ComputedStyle, items: &mut Vec<InlineItem>, available: f32,
    decl_source: NodeId,
) {
    match &dom.nodes[node].kind {
        ferrum_html::NodeKind::Text(text) => {
            let collapsed = style_text(dom, sheets, decl_source, inherited, collapse_ws(text));
            if !collapsed.is_empty() {
                items.push(InlineItem::Text { node, text: collapsed, style: inherited.clone() });
            }
        }
        ferrum_html::NodeKind::Element { tag, .. } => {
            if tag == "br" { items.push(InlineItem::Break); return; }
            let style = child_style(dom, sheets, node, inherited);
            if style.display == Display::None { return; }
            if is_control(dom.tag(node)) {
                let (w, h) = control_size(dom, sheets, node, &style, available);
                let (control_idx, runs) = make_control_box(l, dom, sheets, node, &style, 0.0, 0.0, w, h);
                items.push(InlineItem::Block {
                    box_idx: control_idx, style: style.clone(), width: w, height: h,
                    x: 0.0, y: 0.0, boxes: control_idx + 1..l.boxes.len(), runs,
                });
                return;
            }
            if style.display == Display::Inline && dom.tag(node) != Some("img") {
                let children = dom.nodes[node].children.clone();
                for child in children { collect_inline(l, dom, sheets, child, &style, items, available, node); }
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
    fn letter_spacing_widens_text() {
        let sheets = vec![ferrum_css::parse(".sp{letter-spacing:4px}")];
        let dom = ferrum_html::parse(
            "<html><body><div>привет</div><div class='sp'>привет</div></body></html>",
        );
        let l = layout(&dom, &sheets, 300.0);
        let plain = l.runs.iter().find(|r| r.text == "привет").unwrap();
        let spaced = l.runs.iter().find(|r| r.text.starts_with('п') && r.text != "привет").unwrap();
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

