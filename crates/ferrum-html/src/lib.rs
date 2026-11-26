//! HTML tokenizer + tree builder and a DOM arena. Written from scratch.

use std::collections::HashMap;

pub type NodeId = usize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr(pub String, pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Document,
    Doctype(String),
    Element { tag: String, attrs: Vec<Attr> },
    Text(String),
    Comment(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

pub struct Dom {
    pub nodes: Vec<Node>,
    pub root: NodeId,
    ids: HashMap<String, NodeId>,
}

impl Dom {
    pub fn new() -> Self {
        Self {
            nodes: vec![Node { kind: NodeKind::Document, parent: None, children: Vec::new() }],
            root: 0,
            ids: HashMap::new(),
        }
    }
    pub fn add(&mut self, kind: NodeKind, parent: NodeId) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node { kind, parent: Some(parent), children: Vec::new() });
        self.nodes[parent].children.push(id);
        if let NodeKind::Element { attrs, .. } = &self.nodes[id].kind {
            if let Some(v) = attrs.iter().find(|a| a.0 == "id") { self.ids.insert(v.1.clone(), id); }
        }
        id
    }
    pub fn document_element(&self) -> Option<NodeId> {
        self.nodes[self.root].children.iter().copied().find(|&id| matches!(self.nodes[id].kind, NodeKind::Element { .. }))
    }
    pub fn by_id(&self, id: &str) -> Option<NodeId> { self.ids.get(id).copied() }
    pub fn tag(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind { NodeKind::Element { tag, .. } => Some(tag), _ => None }
    }
    pub fn is_element(&self, id: NodeId) -> bool { self.tag(id).is_some() }
    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        match &self.nodes[id].kind {
            NodeKind::Element { attrs, .. } => attrs.iter().find(|a| a.0 == name).map(|a| a.1.as_str()),
            _ => None,
        }
    }
    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        if let NodeKind::Element { attrs, .. } = &mut self.nodes[id].kind {
            if let Some(a) = attrs.iter_mut().find(|a| a.0 == name) { a.1 = value.to_string(); }
            else { attrs.push(Attr(name.to_string(), value.to_string())); }
            if name == "id" { self.ids.insert(value.to_string(), id); }
        }
    }
    pub fn text_content(&self, id: NodeId) -> String {
        match &self.nodes[id].kind {
            NodeKind::Text(s) => s.clone(),
            NodeKind::Comment(_) | NodeKind::Doctype(_) => String::new(),
            _ => self.nodes[id].children.iter().map(|&c| self.text_content(c)).collect::<Vec<_>>().join(""),
        }
    }
    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        let children = self.nodes[id].children.clone();
        for c in children { self.remove(c); }
        if !text.is_empty() { self.add(NodeKind::Text(text.to_string()), id); }
    }
    pub fn remove(&mut self, id: NodeId) {
        let Some(parent) = self.nodes[id].parent else { return };
        self.nodes[parent].children.retain(|&c| c != id);
        self.nodes[id].parent = None;
        if let NodeKind::Element { attrs, .. } = &self.nodes[id].kind {
            if let Some(v) = attrs.iter().find(|a| a.0 == "id") { self.ids.remove(&v.1); }
        }
    }
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if let Some(old) = self.nodes[child].parent {
            self.nodes[old].children.retain(|&c| c != child);
        }
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }
    pub fn query_selector_all(&self, selector: &str) -> Vec<NodeId> {
        let mut out = Vec::new();
        self.walk(self.root, &mut |id| {
            if self.matches(id, selector) { out.push(id); }
        });
        out
    }
    pub fn query_selector(&self, selector: &str) -> Option<NodeId> {
        self.query_selector_all(selector).into_iter().next()
    }
    fn walk<F: FnMut(NodeId)>(&self, id: NodeId, f: &mut F) {
        f(id);
        for &c in &self.nodes[id].children { self.walk(c, f); }
    }
    pub fn matches(&self, id: NodeId, selector: &str) -> bool {
        let selector = selector.trim();
        if selector.is_empty() { return false; }
        let simple = |s: &str| -> bool { match_simple(self, id, s) };
        if selector.contains(' ') {
            let parts: Vec<&str> = selector.split_whitespace().collect();
            if !simple(parts.last().unwrap()) { return false; }
            let mut ancestor = self.nodes[id].parent;
            for part in parts[..parts.len() - 1].iter().rev() {
                let mut found = false;
                while let Some(p) = ancestor {
                    if self.is_element(p) && simple_at(self, p, part) { found = true; ancestor = self.nodes[p].parent; break; }
                    ancestor = self.nodes[p].parent;
                }
                if !found { return false; }
            }
            return true;
        }
        simple(selector)
    }
    pub fn serialize(&self, id: NodeId) -> String {
        let mut s = String::new();
        self.serialize_into(id, &mut s);
        s
    }
    fn serialize_into(&self, id: NodeId, out: &mut String) {
        match &self.nodes[id].kind {
            NodeKind::Document => for &c in &self.nodes[id].children { self.serialize_into(c, out); },
            NodeKind::Doctype(d) => out.push_str(&format!("<!DOCTYPE {d}>")),
            NodeKind::Comment(c) => out.push_str(&format!("<!--{c}-->")),
            NodeKind::Text(t) => out.push_str(&escape_text(t)),
            NodeKind::Element { tag, attrs } => {
                out.push('<'); out.push_str(tag);
                for a in attrs { out.push_str(&format!(" {}=\"{}\"", a.0, escape_attr(&a.1))); }
                out.push('>');
                if !VOID.contains(&tag.as_str()) {
                    for &c in &self.nodes[id].children { self.serialize_into(c, out); }
                    out.push_str("</"); out.push_str(tag); out.push('>');
                }
            }
        }
    }
    pub fn title(&self) -> String {
        self.query_selector("title").map(|id| self.text_content(id)).unwrap_or_default()
    }
}

fn simple_at(dom: &Dom, id: NodeId, s: &str) -> bool { match_simple(dom, id, s) }

/// Match a compound selector: `div.foo#bar[data-x]:first-child`.
fn match_simple(dom: &Dom, id: NodeId, s: &str) -> bool {
    if !dom.is_element(id) { return false; }
    let bytes = s.as_bytes();
    let mut end = 0;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'*')) { end += 1; }
    let tag = &s[..end];
    if !tag.is_empty() && tag != "*" && !dom.tag(id).map(|t| t.eq_ignore_ascii_case(tag)).unwrap_or(false) { return false; }
    let mut rest = &s[end..];
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            let n = r.find(|c: char| c == '.' || c == '#' || c == '[' || c == ':').unwrap_or(r.len());
            let cls = &r[..n];
            if !dom.attr(id, "class").map(|c| c.split_whitespace().any(|x| x == cls)).unwrap_or(false) { return false; }
            rest = &r[n..];
        } else if let Some(r) = rest.strip_prefix('#') {
            let n = r.find(|c: char| c == '.' || c == '#' || c == '[' || c == ':').unwrap_or(r.len());
            if dom.attr(id, "id") != Some(&r[..n]) { return false; }
            rest = &r[n..];
        } else if let Some(r) = rest.strip_prefix('[') {
            let n = r.find(']').unwrap_or(r.len());
            let expr = &r[..n];
            let (name, want) = expr.split_once('=').unwrap_or((expr, ""));
            match dom.attr(id, name) {
                Some(v) => if v != want { return false; },
                None => return false,
            }
            rest = &r[(n + 1).min(r.len())..];
        } else if rest.starts_with(':') {
            // Pseudo-classes other than first-child/last-child are not matched here.
            rest = &rest[1..];
            let n = rest.find(|c: char| c == '.' || c == '#' || c == '[' || c == ':').unwrap_or(rest.len());
            let name = &rest[..n];
            let parent = dom.nodes[id].parent;
            let ok = match name {
                "first-child" => parent.and_then(|p| dom.nodes[p].children.first()) == Some(&id),
                "last-child" => parent.and_then(|p| dom.nodes[p].children.last()) == Some(&id),
                _ => true,
            };
            if !ok { return false; }
            rest = &rest[n..];
        } else { return false; }
    }
    true
}

fn escape_text(s: &str) -> String { s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;") }
fn escape_attr(s: &str) -> String { s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;") }

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Doctype(String),
    Start { tag: String, attrs: Vec<Attr>, self_closing: bool },
    End(String),
    Text(String),
    Comment(String),
}

pub struct Tokenizer<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> Tokenizer<'a> {
    pub fn new(s: &'a str) -> Self { Self { s: s.as_bytes(), pos: 0 } }
    pub fn tokenize(mut self) -> Vec<Token> {
        let mut out = Vec::new();
        while self.pos < self.s.len() {
            if self.s[self.pos] == b'<' {
                if self.s[self.pos..].starts_with(b"<!--") {
                    let end = self.find(b"-->");
                    let text = String::from_utf8_lossy(&self.s[self.pos + 4..end]).into_owned();
                    out.push(Token::Comment(text));
                    self.pos = (end + 3).min(self.s.len());
                } else if starts_ci(&self.s[self.pos..], b"<!doctype") {
                    let end = self.find(b">");
                    let mut d = String::from_utf8_lossy(&self.s[self.pos + 2..end]).into_owned();
                    if let Some(rest) = d.get_mut(..7) { if rest.eq_ignore_ascii_case("doctype") { d = d[7..].trim().to_string(); } }
                    out.push(Token::Doctype(d));
                    self.pos = end + 1;
                } else if self.s[self.pos..].starts_with(b"</") {
                    let end = self.find(b">");
                    let name = String::from_utf8_lossy(&self.s[self.pos + 2..end]).trim().to_ascii_lowercase();
                    let name = name.split_whitespace().next().unwrap_or("").trim_end_matches('/').to_string();
                    out.push(Token::End(name));
                    self.pos = end + 1;
                } else if self.s[self.pos + 1].is_ascii_alphabetic() {
                    out.push(self.tag());
                } else {
                    out.push(Token::Text("<".into()));
                    self.pos += 1;
                }
            } else {
                let end = self.find(b"<");
                let text = decode_entities(&String::from_utf8_lossy(&self.s[self.pos..end]));
                if !text.is_empty() { out.push(Token::Text(text)); }
                self.pos = end;
            }
        }
        out
    }
    fn find(&self, needle: &[u8]) -> usize {
        self.s[self.pos..].windows(needle.len()).position(|w| w == needle).map(|i| i + self.pos).unwrap_or(self.s.len())
    }
    fn tag(&mut self) -> Token {
        self.pos += 1; // <
        let start = self.pos;
        while self.pos < self.s.len() && (self.s[self.pos].is_ascii_alphanumeric() || matches!(self.s[self.pos], b'-' | b':' | b'_')) { self.pos += 1; }
        let tag = String::from_utf8_lossy(&self.s[start..self.pos]).to_ascii_lowercase();
        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            if self.pos >= self.s.len() { break; }
            if self.s[self.pos] == b'>' { self.pos += 1; break; }
            if self.s[self.pos] == b'/' && self.s.get(self.pos + 1) == Some(&b'>') {
                self_closing = true; self.pos += 2; break;
            }
            let ns = self.pos;
            while self.pos < self.s.len() && !matches!(self.s[self.pos], b'=' | b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/') { self.pos += 1; }
            let name = String::from_utf8_lossy(&self.s[ns..self.pos]).to_ascii_lowercase();
            self.skip_ws();
            let mut value = String::new();
            if self.s.get(self.pos) == Some(&b'=') {
                self.pos += 1;
                self.skip_ws();
                if matches!(self.s.get(self.pos), Some(b'"') | Some(b'\'')) {
                    let q = self.s[self.pos]; self.pos += 1;
                    let vs = self.pos;
                    while self.pos < self.s.len() && self.s[self.pos] != q { self.pos += 1; }
                    value = decode_entities(&String::from_utf8_lossy(&self.s[vs..self.pos]));
                    if self.pos < self.s.len() { self.pos += 1; }
                } else {
                    let vs = self.pos;
                    while self.pos < self.s.len() && !self.s[self.pos].is_ascii_whitespace() && self.s[self.pos] != b'>' { self.pos += 1; }
                    value = decode_entities(&String::from_utf8_lossy(&self.s[vs..self.pos]));
                }
            }
            if !name.is_empty() { attrs.push(Attr(name, value)); }
        }
        Token::Start { tag, attrs, self_closing }
    }
    fn skip_ws(&mut self) { while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() { self.pos += 1; } }
}

fn starts_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay[..needle.len()].eq_ignore_ascii_case(needle)
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') { return s.to_string(); }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        if let Some(j) = rest.find(';') {
            let name = &rest[..j];
            let decoded = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32).map(|c| c.to_string())
            } else if let Some(dec) = name.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string())
            } else {
                let named = match name {
                    "amp" => "&", "lt" => "<", "gt" => ">", "quot" => "\"", "apos" => "'",
                    "nbsp" => "\u{a0}", "copy" => "©", "reg" => "®", "trade" => "™",
                    "mdash" => "—", "ndash" => "–", "hellip" => "…", "laquo" => "«",
                    "raquo" => "»", "lsquo" => "‘", "rsquo" => "’", "ldquo" => "“", "rdquo" => "”",
                    "minus" => "−", "times" => "×", "divide" => "÷", "plusmn" => "±",
                    "euro" => "€", "pound" => "£", "yen" => "¥", "cent" => "¢", "rub" | "rouble" => "₽",
                    "deg" => "°", "sect" => "§", "para" => "¶", "middot" => "·", "bull" => "•",
                    "sim" => "∼", "ne" => "≠", "le" => "≤", "ge" => "≥", "infin" => "∞",
                    "larr" => "←", "rarr" => "→", "uarr" => "↑", "darr" => "↓", "harr" => "↔",
                    "alpha" => "α", "beta" => "β", "gamma" => "γ", "delta" => "δ",
                    "pi" => "π", "sigma" => "σ", "omega" => "ω",
                    _ => "",
                };
                if named.is_empty() { None } else { Some(named.to_string()) }
            };
            if let Some(d) = decoded { out.push_str(&d); rest = &rest[j + 1..]; continue; }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

pub fn parse(input: &str) -> Dom {
    let mut dom = Dom::new();
    let mut stack = vec![dom.root];
    let mut head_done = false;
    let tokens = Tokenizer::new(input).tokenize();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].clone();
        i += 1;
        match tok {
            Token::Doctype(d) => { dom.add(NodeKind::Doctype(d), dom.root); }
            Token::Comment(c) => { let p = *stack.last().unwrap(); dom.add(NodeKind::Comment(c), p); }
            Token::Text(t) => {
                if t.trim().is_empty() && stack.len() > 1 { continue; }
                let p = *stack.last().unwrap();
                dom.add(NodeKind::Text(t), p);
            }
            Token::Start { tag, attrs, self_closing } => {
                if tag == "html" && dom.document_element().is_none() {
                    let id = dom.add(NodeKind::Element { tag, attrs }, *stack.last().unwrap());
                    if !self_closing { stack.push(id); }
                    continue;
                }
                if stack.len() == 1 && tag != "html" {
                    let html = dom.add(NodeKind::Element { tag: "html".into(), attrs: Vec::new() }, dom.root);
                    stack.push(html);
                }
                if tag == "body" && !head_done {
                    let has_head = dom.nodes[*stack.last().unwrap()].children.iter().any(|&c| dom.tag(c) == Some("head"));
                    if !has_head {
                        let head = dom.add(NodeKind::Element { tag: "head".into(), attrs: Vec::new() }, *stack.last().unwrap());
                        stack.push(head);
                    }
                    head_done = true;
                    while stack.len() > 1 && dom.tag(*stack.last().unwrap()) != Some("html") { stack.pop(); }
                }
                if !head_done && matches!(tag.as_str(), "meta" | "link" | "title" | "style" | "script" | "base") {
                    let has_head = stack.iter().any(|&s| dom.tag(s) == Some("head"));
                    if !has_head {
                        let parent = *stack.last().unwrap();
                        let head = dom.add(NodeKind::Element { tag: "head".into(), attrs: Vec::new() }, parent);
                        stack.insert(stack.len() - 1, head);
                    }
                }
                if matches!(tag.as_str(), "p" | "li" | "dt" | "dd" | "tr" | "td" | "th" | "option") {
                    while stack.len() > 1 && dom.tag(*stack.last().unwrap()) == Some(tag.as_str()) {
                        stack.pop();
                    }
                }
                let parent = *stack.last().unwrap();
                let id = dom.add(NodeKind::Element { tag: tag.clone(), attrs }, parent);
                if VOID.contains(&tag.as_str()) || self_closing { continue; }
                if matches!(tag.as_str(), "script" | "style" | "title" | "textarea") {
                    let mut text = String::new();
                    while i < tokens.len() {
                        match &tokens[i] {
                            Token::End(t) if t == &tag => { i += 1; break; }
                            Token::End(_) => break,
                            Token::Text(s) => { text.push_str(s); i += 1; }
                            Token::Start { .. } | Token::Comment(_) | Token::Doctype(_) => { i += 1; }
                        }
                    }
                    if !text.is_empty() { dom.add(NodeKind::Text(text), id); }
                    continue;
                }
                stack.push(id);
            }
            Token::End(tag) => {
                if VOID.contains(&tag.as_str()) { continue; }
                if let Some(pos) = stack.iter().rposition(|&s| dom.tag(s) == Some(tag.as_str())) {
                    stack.truncate(pos);
                }
                if tag == "body" { head_done = true; }
            }
        }
    }
    dom
}

pub fn parse_fragment(input: &str, parent: &mut Dom, id: NodeId) {
    let frag = parse(input);
    let children = frag.nodes[frag.root].children.clone();
    // A fragment's nodes live in another arena; copy them recursively.
    fn copy(src: &Dom, id: NodeId, dst: &mut Dom, parent: NodeId) {
        let kind = match &src.nodes[id].kind {
            NodeKind::Document => return,
            NodeKind::Element { tag, attrs } => NodeKind::Element { tag: tag.clone(), attrs: attrs.clone() },
            NodeKind::Text(t) => NodeKind::Text(t.clone()),
            NodeKind::Comment(c) => NodeKind::Comment(c.clone()),
            NodeKind::Doctype(d) => NodeKind::Doctype(d.clone()),
        };
        let new = dst.add(kind, parent);
        for &c in &src.nodes[id].children { copy(src, c, dst, new); }
    }
    for c in children { copy(&frag, c, parent, id); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn entities() {
        assert_eq!(decode_entities("a&amp;b&#65;&#x42;&nbsp;"), "a&bAB\u{a0}");
        assert_eq!(decode_entities("&laquo;Привет&raquo;&mdash;&#x42;&rub;"), "«Привет»—B₽");
    }
    #[test]
    fn tree() {
        let dom = parse("<html><head><title>T</title></head><body><div id='x' class='a b'>hi<p>there</div></body></html>");
        assert_eq!(dom.title(), "T");
        let x = dom.by_id("x").unwrap();
        assert_eq!(dom.text_content(x), "hithere");
        assert!(dom.matches(x, "div.a"));
        assert_eq!(dom.query_selector_all("p").len(), 1);
    }
    #[test]
    fn void_and_implicit() {
        let dom = parse("<p>one<br>two<img src=x>");
        assert_eq!(dom.query_selector_all("html").len(), 1);
        assert_eq!(dom.query_selector_all("br").len(), 1);
        assert_eq!(dom.query_selector_all("img").len(), 1);
        assert_eq!(dom.attr(dom.query_selector("img").unwrap(), "src"), Some("x"));
    }
}
