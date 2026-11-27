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
        let id = self.create(kind);
        self.nodes[id].parent = Some(parent);
        self.nodes[parent].children.push(id);
        id
    }
    /// Create a detached node. JS `createElement` must not attach it to the tree.
    pub fn create(&mut self, kind: NodeKind) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(Node { kind, parent: None, children: Vec::new() });
        if let NodeKind::Element { attrs, .. } = &self.nodes[id].kind {
            if let Some(v) = attrs.iter().find(|a| a.0 == "id") { self.ids.insert(v.1.clone(), id); }
        }
        id
    }
    pub fn detach(&mut self, id: NodeId) {
        if let Some(parent) = self.nodes[id].parent {
            self.nodes[parent].children.retain(|&c| c != id);
        }
        self.nodes[id].parent = None;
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
    pub fn is_fragment(&self, id: NodeId) -> bool {
        self.tag(id) == Some("#document-fragment")
    }
    pub fn create_fragment(&mut self, parent: NodeId) -> NodeId {
        self.add(NodeKind::Element {
            tag: "#document-fragment".into(),
            attrs: vec![Attr("style".into(), "display:none".into())],
        }, parent)
    }
    pub fn template_content(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].children.iter().copied().find(|&c| self.is_fragment(c))
    }
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if self.is_fragment(child) {
            let children = std::mem::take(&mut self.nodes[child].children);
            for node in children { self.append_child(parent, node); }
            return;
        }
        if child == parent || self.is_ancestor(child, parent) { return; }
        if let Some(old) = self.nodes[child].parent {
            self.nodes[old].children.retain(|&c| c != child);
        }
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }
    pub fn children(&self, id: NodeId) -> Vec<NodeId> { self.nodes[id].children.clone() }
    pub fn child_nodes(&self, id: NodeId) -> Vec<NodeId> { self.children(id) }
    pub fn element_children(&self, id: NodeId) -> Vec<NodeId> {
        self.children(id).into_iter().filter(|&c| self.is_element(c)).collect()
    }
    pub fn first_element_child(&self, id: NodeId) -> Option<NodeId> { self.element_children(id).into_iter().next() }
    pub fn last_element_child(&self, id: NodeId) -> Option<NodeId> { self.element_children(id).into_iter().last() }
    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent.filter(|&p| self.is_element(p))
    }
    pub fn next_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.nodes[id].parent?;
        let children = self.nodes[parent].children.clone();
        let at = children.iter().position(|&c| c == id)?;
        children[at + 1..].iter().copied().find(|&c| self.is_element(c))
    }
    pub fn previous_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.nodes[id].parent?;
        let children = self.nodes[parent].children.clone();
        let at = children.iter().position(|&c| c == id)?;
        children[..at].iter().rev().copied().find(|&c| self.is_element(c))
    }
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        if self.is_fragment(child) {
            let children = std::mem::take(&mut self.nodes[child].children);
            for node in children { self.insert_before(parent, node, before); }
            return;
        }
        if let Some(old) = self.nodes[child].parent {
            self.nodes[old].children.retain(|&c| c != child);
        }
        self.nodes[child].parent = Some(parent);
        let at = before.and_then(|b| self.nodes[parent].children.iter().position(|&c| c == b))
            .unwrap_or(self.nodes[parent].children.len());
        self.nodes[parent].children.insert(at, child);
    }
    pub fn replace_child(&mut self, parent: NodeId, new: NodeId, old: NodeId) {
        let at = self.nodes[parent].children.iter().position(|&c| c == old);
        if let Some(at) = at {
            self.insert_before(parent, new, Some(old));
            self.remove(old);
            let _ = at;
        }
    }
    pub fn clone_node(&mut self, id: NodeId, parent: NodeId, deep: bool) -> NodeId {
        let kind = match &self.nodes[id].kind {
            NodeKind::Element { tag, attrs } => NodeKind::Element { tag: tag.clone(), attrs: attrs.clone() },
            NodeKind::Text(t) => NodeKind::Text(t.clone()),
            NodeKind::Comment(c) => NodeKind::Comment(c.clone()),
            NodeKind::Doctype(d) => NodeKind::Doctype(d.clone()),
            NodeKind::Document => NodeKind::Document,
        };
        let copy = self.add(kind, parent);
        if deep {
            let children = self.nodes[id].children.clone();
            for child in children {
                let nested = self.clone_node(child, copy, true);
                self.nodes[nested].parent = Some(copy);
            }
        }
        copy
    }
    pub fn get_elements_by_tag_name(&self, tag: &str) -> Vec<NodeId> {
        self.walk_collect(self.root, &mut |id| self.tag(id)
            .map(|t| t.eq_ignore_ascii_case(tag)).unwrap_or(false))
    }
    pub fn get_elements_by_class_name(&self, class: &str) -> Vec<NodeId> {
        self.walk_collect(self.root, &mut |id| self.attr(id, "class")
            .map(|c| c.split_whitespace().any(|x| x == class)).unwrap_or(false))
    }
    pub fn closest(&self, id: NodeId, selector: &str) -> Option<NodeId> {
        let mut current = Some(id);
        while let Some(node) = current {
            if self.is_element(node) && self.matches(node, selector) { return Some(node); }
            current = self.nodes[node].parent;
        }
        None
    }
    pub fn dataset(&self, id: NodeId) -> HashMap<String, String> {
        let mut out = HashMap::new();
        if let NodeKind::Element { attrs, .. } = &self.nodes[id].kind {
            for Attr(name, value) in attrs {
                if let Some(rest) = name.strip_prefix("data-") {
                    let mut key = String::new();
                    let mut upper = false;
                    for ch in rest.chars() {
                        if ch == '-' { upper = true; }
                        else if upper {
                            key.extend(ch.to_uppercase());
                            upper = false;
                        } else { key.push(ch); }
                    }
                    if !key.is_empty() { out.insert(key, value.clone()); }
                }
            }
        }
        out
    }
    pub fn set_attribute_ns(&mut self, id: NodeId, namespace: &str, name: &str, value: &str) {
        let qualified = if namespace.is_empty() { name.to_string() } else { format!("{namespace}:{name}") };
        self.set_attr(id, &qualified, value);
    }
    pub fn is_ancestor(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut current = self.nodes[node].parent;
        while let Some(parent) = current {
            if parent == ancestor { return true; }
            current = self.nodes[parent].parent;
        }
        false
    }
    fn walk_collect<F: FnMut(NodeId) -> bool>(&self, id: NodeId, predicate: &mut F) -> Vec<NodeId> {
        let mut out = Vec::new();
        if predicate(id) { out.push(id); }
        for &child in &self.nodes[id].children {
            out.extend(self.walk_collect(child, predicate));
        }
        out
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
            NodeKind::Element { tag, attrs } if tag == "#document-fragment" => {
                for &c in &self.nodes[id].children { self.serialize_into(c, out); }
            }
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
            let (name, op, want, insensitive) = if let Some((lhs, rhs)) = expr.split_once('=') {
                let op_len = if lhs.ends_with(&['~', '|', '^', '$', '*'][..]) { 1 } else { 0 };
                let (op, value) = if op_len == 1 { (&lhs[lhs.len() - 1..], &rhs[1..]) } else { ("", rhs) };
                let insensitive = value.ends_with(" i");
                (lhs[..lhs.len() - op_len].trim(), op, value.trim_end_matches(" i").trim_matches(|c| c == '"' || c == '\'').trim(), insensitive)
            } else { (expr.trim(), "", "", false) };
            let equal = |a: &str, b: &str| if insensitive { a.eq_ignore_ascii_case(b) } else { a == b };
            let ok = match dom.attr(id, name) {
                None => false,
                Some(v) => match op {
                    "" | "=" => equal(v, want),
                    "~" | "~=" => v.split_whitespace().any(|x| equal(x, want)),
                    "|" | "|=" => v.split('-').any(|x| equal(x, want)),
                    "^" | "^=" => !want.is_empty() && v.starts_with(want),
                    "$" | "$=" => !want.is_empty() && v.ends_with(want),
                    "*" | "*=" => !want.is_empty() && v.contains(want),
                    _ => false,
                },
            };
            if !ok { return false; }
            rest = &r[(n + 1).min(r.len())..];
        } else if let Some(r) = rest.strip_prefix(':') {
            if let Some(inner) = r.strip_prefix("not(") {
                let end = inner.find(')').unwrap_or(inner.len());
                if match_simple(dom, id, &inner[..end]) { return false; }
                rest = &inner[(end + 1).min(inner.len())..];
                continue;
            }
            if let Some(inner) = r.strip_prefix("nth-child(") {
                let end = inner.find(')').unwrap_or(inner.len());
                let spec = &inner[..end];
                let parent = dom.nodes[id].parent;
                let siblings: Vec<NodeId> = parent.map(|p| dom.nodes[p].children.clone()).unwrap_or_default();
                let position = siblings.iter().position(|&n| n == id).map(|i| i + 1).unwrap_or(0);
                let ok = if spec == "odd" { position % 2 == 1 }
                    else if spec == "even" { position % 2 == 0 }
                    else if let Some((a, b)) = spec.split_once('n') {
                        let a = match a { "" | "+" => 1, "-" => -1, _ => a.parse::<isize>().unwrap_or(0) };
                        let b = b.trim_start_matches(|c| c == '+' || c == ' ').parse::<isize>().unwrap_or(0);
                        a != 0 && (position as isize - b) % a == 0 && (position as isize - b) / a >= 0
                    } else { spec.parse::<usize>().map(|n| position == n).unwrap_or(false) };
                if !ok { return false; }
                rest = &inner[(end + 1).min(inner.len())..];
                continue;
            }
            let n = r.find(|c: char| c == '.' || c == '#' || c == '[' || c == ':').unwrap_or(r.len());
            let name = &r[..n];
            let parent = dom.nodes[id].parent;
            let siblings: Vec<NodeId> = parent.map(|p| dom.nodes[p].children.clone()).unwrap_or_default();
            let element_index = siblings.iter().filter(|&&n| dom.is_element(n)).position(|&n| n == id);
            let element_count = siblings.iter().filter(|&&n| dom.is_element(n)).count();
            let ok = match name {
                "first-child" => siblings.first() == Some(&id),
                "last-child" => siblings.last() == Some(&id),
                "only-child" => siblings.len() == 1,
                "first-of-type" => element_index == Some(0),
                "last-of-type" => element_index == Some(element_count.saturating_sub(1)),
                "only-of-type" => element_count == 1,
                "empty" => dom.nodes[id].children.is_empty(),
                "root" => id == dom.root || dom.nodes[id].parent == Some(dom.root),
                _ => true,
            };
            if !ok { return false; }
            rest = &r[n..];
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
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        i += 1;
        let name_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'#') { i += 1; }
        let name = &s[name_start..i];
        let semi = i < bytes.len() && bytes[i] == b';';
        if semi { i += 1; }
        let decoded = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32).map(|c| c.to_string())
        } else if let Some(dec) = name.strip_prefix('#') {
            dec.parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string())
        } else {
            named_entity(name).map(|c| c.to_string())
        };
        if let Some(value) = decoded {
            out.push_str(&value);
            continue;
        }
        // Known entities may omit the trailing semicolon in HTML.
        if !semi && matches!(name, "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg" | "trade") {
            if let Some(value) = named_entity(name) { out.push_str(&value); continue; }
        }
        out.push('&');
        i = start + 1;
    }
    out
}

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" => "&", "lt" => "<", "gt" => ">", "quot" => "\"", "apos" => "'",
        "nbsp" => "\u{a0}", "ensp" => "\u{2002}", "emsp" => "\u{2003}", "thinsp" => "\u{2009}",
        "zwnj" => "\u{200c}", "zwj" => "\u{200d}", "lrm" => "\u{200e}", "rlm" => "\u{200f}",
        "copy" => "©", "reg" => "®", "trade" => "™", "mdash" => "—", "ndash" => "–",
        "hellip" => "…", "laquo" => "«", "raquo" => "»", "lsquo" => "‘", "rsquo" => "’",
        "ldquo" => "“", "rdquo" => "”", "sbquo" => "‚", "bdquo" => "„", "permil" => "‰",
        "lsaquo" => "‹", "rsaquo" => "›", "minus" => "−", "times" => "×", "divide" => "÷",
        "plusmn" => "±", "euro" => "€", "pound" => "£", "yen" => "¥", "cent" => "¢",
        "rub" | "rouble" => "₽", "deg" => "°", "sect" => "§", "para" => "¶", "middot" => "·",
        "bull" => "•", "sim" => "∼", "ne" => "≠", "le" => "≤", "ge" => "≥", "infin" => "∞",
        "larr" => "←", "rarr" => "→", "uarr" => "↑", "darr" => "↓", "harr" => "↔",
        "lArr" => "⇐", "rArr" => "⇒", "hArr" => "⇔", "alpha" => "α", "beta" => "β",
        "gamma" => "γ", "delta" => "δ", "epsilon" => "ε", "zeta" => "ζ", "eta" => "η",
        "theta" => "θ", "iota" => "ι", "kappa" => "κ", "lambda" => "λ", "mu" => "μ",
        "nu" => "ν", "xi" => "ξ", "pi" => "π", "rho" => "ρ", "sigma" => "σ", "tau" => "τ",
        "upsilon" => "υ", "phi" => "φ", "chi" => "χ", "psi" => "ψ", "omega" => "ω",
        "AElig" => "Æ", "Aacute" => "Á", "Acirc" => "Â", "Agrave" => "À", "Aring" => "Å",
        "Atilde" => "Ã", "Auml" => "Ä", "Ccedil" => "Ç", "ETH" => "Ð", "Eacute" => "É",
        "Ecirc" => "Ê", "Egrave" => "È", "Euml" => "Ë", "Iacute" => "Í", "Icirc" => "Î",
        "Igrave" => "Ì", "Iuml" => "Ï", "Ntilde" => "Ñ", "Oacute" => "Ó", "Ocirc" => "Ô",
        "Ograve" => "Ò", "Oslash" => "Ø", "Otilde" => "Õ", "Ouml" => "Ö", "THORN" => "Þ",
        "Uacute" => "Ú", "Ucirc" => "Û", "Ugrave" => "Ù", "Uuml" => "Ü", "Yacute" => "Ý",
        "aacute" => "á", "acirc" => "â", "aelig" => "æ", "agrave" => "à", "aring" => "å",
        "atilde" => "ã", "auml" => "ä", "ccedil" => "ç", "eacute" => "é", "ecirc" => "ê",
        "egrave" => "è", "eth" => "ð", "euml" => "ë", "iacute" => "í", "icirc" => "î",
        "igrave" => "ì", "iuml" => "ï", "ntilde" => "ñ", "oacute" => "ó", "ocirc" => "ô",
        "ograve" => "ò", "oslash" => "ø", "otilde" => "õ", "ouml" => "ö", "szlig" => "ß",
        "thorn" => "þ", "uacute" => "ú", "ucirc" => "û", "ugrave" => "ù", "uuml" => "ü",
        "yacute" => "ý", "yuml" => "ÿ", "OElig" => "Œ", "oelig" => "œ", "Scaron" => "Š",
        "scaron" => "š", "Yuml" => "Ÿ", "fnof" => "ƒ", "circ" => "ˆ", "tilde" => "˜",
        "Alpha" => "Α", "Beta" => "Β", "Gamma" => "Γ", "Delta" => "Δ", "Pi" => "Π",
        "Sigma" => "Σ", "Omega" => "Ω", "forall" => "∀", "part" => "∂", "exist" => "∃",
        "empty" => "∅", "nabla" => "∇", "isin" => "∈", "notin" => "∉", "ni" => "∋",
        "prod" => "∏", "sum" => "∑", "radic" => "√", "prop" => "∝", "ang" => "∠",
        "and" => "∧", "or" => "∨", "cap" => "∩", "cup" => "∪", "int" => "∫",
        "there4" => "∴", "because" => "∵", "asymp" => "≈", "equiv" => "≡", "sub" => "⊂",
        "sup" => "⊃", "sube" => "⊆", "supe" => "⊇", "oplus" => "⊕", "otimes" => "⊗",
        "perp" => "⊥", "sdot" => "⋅", "lceil" => "⌈", "rceil" => "⌉", "lfloor" => "⌊",
        "rfloor" => "⌋", "lang" => "〈", "rang" => "〉", "loz" => "◊", "spades" => "♠",
        "clubs" => "♣", "hearts" => "♥", "diams" => "♦",
        _ => return None,
    })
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
                if tag == "option" || tag == "optgroup" {
                    while stack.len() > 1 && matches!(dom.tag(*stack.last().unwrap()), Some("option" | "optgroup")) { stack.pop(); }
                }
                let parent = *stack.last().unwrap();
                let id = dom.add(NodeKind::Element { tag: tag.clone(), attrs }, parent);
                if tag == "template" {
                    stack.push(id);
                    let content = dom.create_fragment(id);
                    stack.push(content);
                    continue;
                }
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
                if tag == "template" {
                    if let Some(pos) = stack.iter().rposition(|&s| dom.tag(s) == Some("template")) {
                        stack.truncate(pos);
                    }
                    continue;
                }
                if let Some(pos) = stack.iter().rposition(|&s| dom.tag(s) == Some(tag.as_str())) {
                    let mut reopen = Vec::new();
                    if pos + 1 < stack.len() {
                        for &node in &stack[pos + 1..] {
                            let t = dom.tag(node).unwrap_or("").to_ascii_lowercase();
                            if matches!(t.as_str(), "b" | "i" | "em" | "strong" | "u" | "s" | "a" | "span" | "small" | "mark") {
                                if let NodeKind::Element { tag, attrs } = &dom.nodes[node].kind {
                                    reopen.push((tag.clone(), attrs.clone()));
                                }
                            }
                        }
                    }
                    stack.truncate(pos);
                    for (tag, attrs) in reopen {
                        let p = *stack.last().unwrap();
                        let node = dom.add(NodeKind::Element { tag, attrs }, p);
                        stack.push(node);
                    }
                }
                if tag == "body" { head_done = true; }
            }
        }
    }
    dom
}

pub fn parse_fragment(input: &str, parent: &mut Dom, id: NodeId) {
    let frag = parse(input);
    let mut children = frag.nodes[frag.root].children.clone();
    // Unwrap implicit html/body wrappers; fragments insert their contents, not the document shell.
    if let Some(html) = children.iter().copied().find(|&n| frag.tag(n) == Some("html")) {
        children = frag.nodes[html].children.clone();
    }
    if let Some(body) = children.iter().copied().find(|&n| frag.tag(n) == Some("body")) {
        children = frag.nodes[body].children.clone();
    }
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
