//! Box model layout: block stacking, inline text flow and word wrapping.

use ferrum_css::{ComputedStyle, Display, Stylesheet, compute};
use ferrum_html::{Dom, NodeId};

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

pub fn layout(dom: &Dom, sheets: &[Stylesheet], viewport_width: f32) -> Layout {
    let mut l = Layout { boxes: Vec::new(), runs: Vec::new(), width: viewport_width, height: 0.0 };
    let root = dom.document_element().unwrap_or(dom.root);
    let style = compute(dom, root, sheets, None);
    let idx = l.push_box(Box { node: Some(root), x: 0.0, y: 0.0, width: viewport_width, height: 0.0, style, children: Vec::new(), runs: Vec::new() });
    let avail = viewport_width - l.boxes[idx].style.margin.horizontal() - l.boxes[idx].style.padding.horizontal();
    let (children_h, _) = layout_children(&mut l, dom, sheets, root, 8.0, 8.0, avail, idx);
    l.boxes[idx].height = children_h;
    l.height = children_h + 16.0;
    l
}

impl Layout {
    fn push_box(&mut self, b: Box) -> usize {
        let i = self.boxes.len();
        self.boxes.push(b);
        i
    }
}

fn layout_children(
    l: &mut Layout, dom: &Dom, sheets: &[Stylesheet], parent: NodeId,
    start_x: f32, start_y: f32, available: f32, parent_idx: usize,
) -> (f32, f32) {
    let mut y = start_y;
    let pstyle = l.boxes[parent_idx].style.clone();
    let x = start_x + pstyle.padding.left + pstyle.border_width.left;
    let content_width = available - pstyle.padding.horizontal() - pstyle.border_width.horizontal();
    let mut inline_buf: Vec<(NodeId, String, ComputedStyle)> = Vec::new();

    let flush_inline = |l: &mut Layout, buf: &mut Vec<(NodeId, String, ComputedStyle)>, y: &mut f32| {
        if buf.is_empty() { return; }
        let lines = wrap_lines(buf, content_width);
        for line in lines {
            let mut cursor = x;
            for (node, text, style) in line {
                let w = measure_styled(&text, style.font_size, style.font_weight >= 600);
                let line_h = style.line_height.max(style.font_size * 1.1);
                let idx = l.runs.len();
                l.runs.push(Run { text, x: cursor, y: *y + (line_h - style.font_size) * 0.75, width: w, height: line_h, style, node });
                l.boxes[parent_idx].runs.push(idx);
                cursor += w;
            }
            *y += l.runs.last().map(|r| r.height).unwrap_or(16.0);
        }
        buf.clear();
    };

    for &child in &dom.nodes[parent].children {
        match &dom.nodes[child].kind {
            ferrum_html::NodeKind::Text(text) => {
                let collapsed = collapse_ws(text);
                if !collapsed.is_empty() {
                    inline_buf.push((child, collapsed, pstyle.clone()));
                }
            }
            ferrum_html::NodeKind::Element { tag, .. } => {
                let style = compute(dom, child, sheets, Some(&pstyle));
                if style.display == Display::None { continue; }
                if style.display == Display::Inline {
                    let text = dom.text_content(child);
                    let collapsed = collapse_ws(&text);
                    if !collapsed.is_empty() { inline_buf.push((child, collapsed, style)); }
                    continue;
                }
                flush_inline(l, &mut inline_buf, &mut y);
                if tag == "img" {
                    let w = style.width.unwrap_or_else(|| dom.attr(child, "width").and_then(|v| v.parse().ok()).unwrap_or(120.0));
                    let h = style.height.unwrap_or_else(|| dom.attr(child, "height").and_then(|v| v.parse().ok()).unwrap_or(90.0));
                    let idx = l.push_box(Box {
                        node: Some(child), x: x + style.margin.left, y: y + style.margin.top,
                        width: w, height: h, style: style.clone(), children: Vec::new(), runs: Vec::new(),
                    });
                    l.boxes[parent_idx].children.push(idx);
                    y += h + style.margin.vertical();
                    continue;
                }
                let box_x = x + style.margin.left;
                let box_y = y + style.margin.top;
                let box_width = style.width.unwrap_or(content_width - style.margin.horizontal());
                let idx = l.push_box(Box {
                    node: Some(child), x: box_x, y: box_y, width: box_width, height: 0.0,
                    style: style.clone(), children: Vec::new(), runs: Vec::new(),
                });
                l.boxes[parent_idx].children.push(idx);
                let inner_avail = box_width;
                let save = l.boxes[idx].style.clone();
                let (h, _) = layout_children(l, dom, sheets, child, box_x, box_y, inner_avail, idx);
                l.boxes[idx].style = save;
                l.boxes[idx].height = h;
                y += h + style.margin.vertical() + style.padding.vertical() + style.border_width.vertical();
            }
            _ => {}
        }
    }
    flush_inline(l, &mut inline_buf, &mut y);
    (y - start_y, x)
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !out.is_empty() { space = true; }
        } else {
            if space { out.push(' '); space = false; }
            out.push(c);
        }
    }
    out
}

fn wrap_lines(items: &[(NodeId, String, ComputedStyle)], max_width: f32) -> Vec<Vec<(NodeId, String, ComputedStyle)>> {
    let mut lines = Vec::new();
    let mut current: Vec<(NodeId, String, ComputedStyle)> = Vec::new();
    let mut width = 0.0;
    let max_width = max_width.max(1.0);
    for (node, text, style) in items {
        let bold = style.font_weight >= 600;
        for token in split_words(text) {
            if token.trim().is_empty() && current.is_empty() { continue; }
            let w = measure_styled(&token, style.font_size, bold);
            if width + w > max_width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                width = 0.0;
                if token.trim().is_empty() { continue; }
            }
            if w <= max_width {
                width += w;
                current.push((*node, token, style.clone()));
                continue;
            }
            // A single word wider than the line: break it at character boundaries.
            let mut chunk = String::new();
            for ch in token.chars() {
                let char_w = measure_styled(&ch.to_string(), style.font_size, bold);
                let chunk_w = measure_styled(&chunk, style.font_size, bold);
                if !chunk.is_empty() && width + chunk_w + char_w > max_width {
                    current.push((*node, std::mem::take(&mut chunk), style.clone()));
                    lines.push(std::mem::take(&mut current));
                    width = 0.0;
                }
                chunk.push(ch);
            }
            if !chunk.is_empty() {
                width += measure_styled(&chunk, style.font_size, bold);
                current.push((*node, chunk, style.clone()));
            }
        }
    }
    if !current.is_empty() { lines.push(current); }
    lines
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
        let lines = wrap_lines(&items, 40.0);
        assert!(lines.len() > 1);
        assert!(lines.iter().flatten().all(|(_, text, _)| measure(text, 16.0) <= 41.0));
    }
}
