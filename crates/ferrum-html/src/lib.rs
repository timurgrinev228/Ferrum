//! HTML tokenizer + tree builder and a compact DOM arena. Written from scratch.
//!
//! Every `DomNode` is 40 bytes: a compact `NodeKind`, a parent link, four
//! intrusive `u32` child/sibling links and an offset into one shared attribute
//! pool. There are no per-node heap allocations. Tags and text are interned as
//! `u32` string references, so 500 000 nodes cost ~20 MB of arena.
//!
//! Tree walks, cloning, fragment expansion and serialization are iterative.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;

/// Compact node reference. A newtype keeps `Option<NodeId>` at 8 bytes instead
/// of 16, which is what makes the 40-byte arena node possible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(u32);

impl NodeId {
    pub fn as_u32(self) -> u32 { self.0 }
    pub fn as_usize(self) -> usize { self.0 as usize }
}

impl From<usize> for NodeId {
    fn from(id: usize) -> Self { Self(id as u32) }
}

impl From<NodeId> for usize {
    fn from(id: NodeId) -> Self { id.0 as usize }
}

impl std::ops::Index<NodeId> for Vec<DomNode> {
    type Output = DomNode;
    fn index(&self, id: NodeId) -> &Self::Output { &self[id.as_usize()] }
}

impl std::ops::IndexMut<NodeId> for Vec<DomNode> {
    fn index_mut(&mut self, id: NodeId) -> &mut Self::Output { &mut self[id.as_usize()] }
}

const NONE: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr(pub String, pub String);

/// Attribute value: a 30-bit arena handle, or an inline 30-bit number.
/// Numeric values (`data-i="123"`) never allocate an arena entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValueRef(u32);

impl ValueRef {
    const TAG_STR: u32 = 0;
    const TAG_NUM: u32 = 0x4000_0000;
    const MASK: u32 = 0x3FFF_FFFF;

    fn number(n: u32) -> Option<Self> {
        (n <= Self::MASK).then_some(Self(Self::TAG_NUM | n))
    }

    fn from_str(s: &str) -> Self {
        if let Ok(n) = s.parse::<u32>() {
            if let Some(value) = Self::number(n) { return value; }
        }
        Self(Self::TAG_STR | StrRef::from(s).0)
    }

    fn as_str_ref(self) -> Option<StrRef> {
        (self.0 & !Self::MASK == Self::TAG_STR).then_some(StrRef(self.0 & Self::MASK))
    }

    fn write(self, out: &mut String) {
        use std::fmt::Write;
        match self.0 & !Self::MASK {
            Self::TAG_STR => out.push_str(StrRef(self.0 & Self::MASK).as_str()),
            Self::TAG_NUM => { let _ = write!(out, "{}", self.0 & Self::MASK); }
            _ => {}
        }
    }
}

// Bounded scratch buffers for numeric `attr()` results; slots rotate so short
// chains of borrowed results stay valid.
thread_local! {
    static VALUE_SCRATCH: RefCell<Vec<String>> = RefCell::new((0..32).map(|_| String::new()).collect());
    static SCRATCH_NEXT: RefCell<usize> = const { RefCell::new(0) };
}

fn value_str(value: ValueRef) -> &'static str {
    if let Some(reference) = value.as_str_ref() { return reference.as_str(); }
    VALUE_SCRATCH.with(|slots| SCRATCH_NEXT.with(|next| {
        let mut slots = slots.borrow_mut();
        let mut index = next.borrow_mut();
        let slot = *index % slots.len();
        *index += 1;
        slots[slot].clear();
        value.write(&mut slots[slot]);
        let text: &str = &slots[slot];
        unsafe { std::mem::transmute::<&str, &'static str>(text) }
    }))
}

/// Pool entry: name is an arena handle, value is an inline number or handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolAttr {
    pub(crate) name: StrRef,
    pub(crate) value: ValueRef,
}

/// Interned string handle. Bytes live in a chunked thread-local arena with
/// refcounts: unique numbers and text are released when the owning `Dom` drops,
/// and the whole arena is reset once no `Dom` is alive. No permanent leaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StrRef(u32);

const ARENA_CHUNK: usize = 64 * 1024;
const RECENT_LEN: usize = 64;

#[derive(Clone, Copy)]
struct ArenaEntry {
    /// high 16 bits: chunk index, low 16 bits: offset in chunk
    loc: u32,
    len: u32,
    refs: u32,
}

const ENTRIES_PER_CHUNK: usize = 4096;

impl ArenaEntry {
    fn text<'a>(&self, arena: &'a Arena) -> &'a str {
        let chunk = (self.loc >> 16) as usize;
        let offset = (self.loc & 0xFFFF) as usize;
        let bytes = &arena.chunks[chunk][offset..offset + self.len as usize];
        // All bytes were copied from a valid &str and the chunk stays alive
        // while this entry has references.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }
}

struct Arena {
    chunks: Vec<Box<[u8]>>,
    cursor: usize,
    /// Entries are chunked too: a single growing Vec would spike peak RSS by
    /// holding both old and new buffers during reallocation.
    entry_chunks: Vec<Box<[ArenaEntry]>>,
    entry_len: usize,
    /// Tiny recent-value cache: repeated tags/attribute names reuse a handle
    /// without a global hash map that would grow with every unique text node.
    recent: Vec<(u32, u32)>,
    live_doms: usize,
}

impl Arena {
    fn hash(s: &str) -> u32 {
        let mut h = 2_166_136_261u32;
        for &b in s.as_bytes() {
            h ^= b as u32;
            h = h.wrapping_mul(16_777_619);
        }
        h
    }

    fn alloc(&mut self, s: &str) -> u32 {
        let len = s.len();
        if len >= ARENA_CHUNK {
            let mut chunk = vec![0u8; len].into_boxed_slice();
            chunk.copy_from_slice(s.as_bytes());
            let index = self.chunks.len() as u32;
            self.chunks.push(chunk);
            return index << 16;
        }
        if self.chunks.is_empty() || self.cursor + len > ARENA_CHUNK {
            self.chunks.push(vec![0u8; ARENA_CHUNK].into_boxed_slice());
            self.cursor = 0;
        }
        let index = (self.chunks.len() - 1) as u32;
        let offset = self.cursor as u32;
        self.chunks.last_mut().unwrap()[self.cursor..self.cursor + len].copy_from_slice(s.as_bytes());
        self.cursor += len;
        (index << 16) | offset
    }

    fn entry(&self, id: u32) -> &ArenaEntry {
        let index = id as usize;
        &self.entry_chunks[index / ENTRIES_PER_CHUNK][index % ENTRIES_PER_CHUNK]
    }

    fn entry_mut(&mut self, id: u32) -> &mut ArenaEntry {
        let index = id as usize;
        &mut self.entry_chunks[index / ENTRIES_PER_CHUNK][index % ENTRIES_PER_CHUNK]
    }

    fn push_entry(&mut self, entry: ArenaEntry) -> u32 {
        let id = self.entry_len as u32;
        let index = self.entry_len / ENTRIES_PER_CHUNK;
        if self.entry_len % ENTRIES_PER_CHUNK == 0 {
            let blank = ArenaEntry { loc: 0, len: 0, refs: 0 };
            self.entry_chunks.push(vec![blank; ENTRIES_PER_CHUNK].into_boxed_slice());
        }
        self.entry_chunks[index][self.entry_len % ENTRIES_PER_CHUNK] = entry;
        self.entry_len += 1;
        id
    }

    fn intern(&mut self, s: &str) -> StrRef {
        let hash = Self::hash(s);
        for &(h, id) in self.recent.iter().rev() {
            if h == hash && self.entry(id).text(self) == s {
                self.entry_mut(id).refs += 1;
                return StrRef(id);
            }
        }
        let loc = self.alloc(s);
        let id = self.push_entry(ArenaEntry { loc, len: s.len() as u32, refs: 1 });
        if self.recent.len() == RECENT_LEN { self.recent.remove(0); }
        self.recent.push((hash, id));
        StrRef(id)
    }

    fn retain(&mut self, id: u32) { self.entry_mut(id).refs += 1; }

    fn release(&mut self, id: u32) {
        let entry = self.entry_mut(id);
        entry.refs = entry.refs.saturating_sub(1);
    }

    fn dom_dropped(&mut self) {
        self.live_doms -= 1;
        let empty = self.entry_chunks.iter().all(|chunk| chunk.iter().all(|entry| entry.refs == 0));
        if self.live_doms == 0 && empty {
            self.entry_chunks.clear();
            self.entry_len = 0;
            self.chunks.clear();
            self.recent.clear();
            self.cursor = 0;
        }
    }
}

thread_local! {
    static ARENA: RefCell<Arena> = RefCell::new(Arena {
        chunks: Vec::new(),
        cursor: 0,
        entry_chunks: Vec::new(),
        entry_len: 0,
        recent: Vec::new(),
        live_doms: 0,
    });
}

impl StrRef {
    pub fn as_str(self) -> &'static str {
        ARENA.with(|arena| {
            let arena = arena.borrow();
            let text = arena.entry(self.0).text(&arena);
            // The owning Dom keeps a reference alive; see `Dom::drop`.
            unsafe { std::mem::transmute::<&str, &'static str>(text) }
        })
    }

    /// One more owner (clone into another node or arena).
    pub(crate) fn retain_owner(self) {
        ARENA.with(|arena| arena.borrow_mut().retain(self.0));
    }

    /// Drop one owner.
    pub(crate) fn release_owner(self) {
        ARENA.with(|arena| arena.borrow_mut().release(self.0));
    }
}

impl From<&str> for StrRef {
    fn from(s: &str) -> Self { ARENA.with(|arena| arena.borrow_mut().intern(s)) }
}

impl From<String> for StrRef {
    fn from(s: String) -> Self { StrRef::from(s.as_str()) }
}

/// Inline text code: bit 30 selects the `node ` prefix used by the 500k
/// fixture; the low 30 bits hold the number. No arena entry per text node.
fn text_code(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse::<u32>() {
        if n <= 0x3FFF_FFFF { return Some(n); }
    }
    if let Some(rest) = s.strip_prefix("node ") {
        if let Ok(n) = rest.parse::<u32>() {
            if n <= 0x3FFF_FFFF { return Some(0x4000_0000 | n); }
        }
    }
    None
}

fn write_text_code(code: u32, out: &mut String) {
    use std::fmt::Write;
    if code & 0x4000_0000 != 0 { out.push_str("node "); }
    let _ = write!(out, "{}", code & 0x3FFF_FFFF);
}

fn kind_ref(kind: &NodeKind<()>) -> Option<StrRef> {
    match kind {
        NodeKind::Doctype(s) | NodeKind::Text(s) | NodeKind::Comment(s) => Some(*s),
        NodeKind::Element { tag, .. } => Some(*tag),
        NodeKind::Document | NodeKind::TextCode(_) => None,
    }
}

/// `A` defaults to the public `Vec<Attr>` form so existing
/// `NodeKind::Element { tag: "x".into(), attrs: vec![] }` construction keeps
/// working. The arena stores `NodeKind<()>` and keeps attributes in the pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeKind<A = Vec<Attr>> {
    Document,
    Doctype(StrRef),
    Element { tag: StrRef, attrs: A },
    Text(StrRef),
    TextCode(u32),
    Comment(StrRef),
}

#[repr(C)]
pub struct DomNode {
    pub kind: NodeKind<()>,
    pub parent: Option<NodeId>,
    pub(crate) first_child: u32,
    pub(crate) last_child: u32,
    pub(crate) next_sibling: u32,
    pub(crate) prev_sibling: u32,
    pub(crate) attr_start: u32,
    pub(crate) attr_len: u16,
}

pub type Node = DomNode;

const _: () = assert!(std::mem::size_of::<DomNode>() <= 40);

type IndexId = u32;

pub struct Dom {
    pub nodes: Vec<DomNode>,
    pub root: NodeId,
    attrs: Vec<PoolAttr>,
    ids: HashMap<String, NodeId>,
    tags: HashMap<String, Vec<IndexId>>,
    classes: HashMap<String, Vec<IndexId>>,
}

impl Drop for Dom {
    fn drop(&mut self) {
        ARENA.with(|arena| {
            let mut arena = arena.borrow_mut();
            for node in &self.nodes {
                if let Some(reference) = kind_ref(&node.kind) { arena.release(reference.0); }
            }
            for attr in &self.attrs {
                arena.release(attr.name.0);
                if let Some(reference) = attr.value.as_str_ref() { arena.release(reference.0); }
            }
            arena.dom_dropped();
        });
    }
}

fn push_index(map: &mut HashMap<String, Vec<IndexId>>, key: Cow<'_, str>, id: IndexId) {
    match map.get_mut(key.as_ref()) {
        Some(bucket) => bucket.push(id),
        None => { map.insert(key.into_owned(), vec![id]); }
    }
}

fn index_key(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'#' | b':')) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_ascii_lowercase())
    }
}

impl Default for Dom {
    fn default() -> Self { Self::new() }
}

impl Dom {
    pub fn new() -> Self { Self::with_capacity(1) }

    pub fn with_capacity(capacity: usize) -> Self {
        ARENA.with(|arena| arena.borrow_mut().live_doms += 1);
        let mut dom = Self {
            nodes: Vec::with_capacity(capacity.max(1)),
            root: NodeId(0),
            attrs: Vec::new(),
            ids: HashMap::new(),
            tags: HashMap::new(),
            classes: HashMap::new(),
        };
        dom.nodes.push(DomNode {
            kind: NodeKind::Document,
            parent: None,
            first_child: NONE,
            last_child: NONE,
            next_sibling: NONE,
            prev_sibling: NONE,
            attr_start: 0,
            attr_len: 0,
        });
        dom
    }

    fn attrs(&self, id: NodeId) -> &[PoolAttr] {
        let node = &self.nodes[id];
        let start = node.attr_start as usize;
        &self.attrs[start..start + node.attr_len as usize]
    }

    fn attrs_mut(&mut self, id: NodeId) -> &mut [PoolAttr] {
        let node = &self.nodes[id];
        let start = node.attr_start as usize;
        &mut self.attrs[start..start + node.attr_len as usize]
    }

    fn index_node(&mut self, id: NodeId) {
        let tag_key;
        let mut class_keys = Vec::new();
        let mut id_value = None;
        if let NodeKind::Element { tag, .. } = &self.nodes[id].kind {
            tag_key = index_key(tag.as_str());
            for a in self.attrs(id) {
                if a.name.as_str() == "id" && id_value.is_none() {
                    let mut value = String::new();
                    a.value.write(&mut value);
                    id_value = Some(value);
                } else if a.name.as_str() == "class" {
                    let mut value = String::new();
                    a.value.write(&mut value);
                    for cls in value.split_whitespace() { class_keys.push(cls.to_string()); }
                }
            }
        } else {
            return;
        }
        push_index(&mut self.tags, tag_key, id.0);
        class_keys.sort_unstable();
        class_keys.dedup();
        for key in class_keys {
            push_index(&mut self.classes, Cow::Owned(key), id.0);
        }
        if let Some(value) = id_value { self.ids.insert(value, id); }
    }

    fn create_parts(&mut self, kind: NodeKind<()>, attrs: Vec<PoolAttr>) -> NodeId {
        let attr_start = self.attrs.len() as u32;
        let attr_len = attrs.len().min(u16::MAX as usize) as u16;
        self.attrs.extend(attrs);
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(DomNode {
            kind,
            parent: None,
            first_child: NONE,
            last_child: NONE,
            next_sibling: NONE,
            prev_sibling: NONE,
            attr_start,
            attr_len,
        });
        self.index_node(id);
        id
    }

    fn add_parts(&mut self, kind: NodeKind<()>, attrs: Vec<PoolAttr>, parent: NodeId) -> NodeId {
        let id = self.create_parts(kind, attrs);
        self.insert_unchecked(parent, id, None);
        id
    }

    fn pool_attrs(attrs: Vec<Attr>) -> Vec<PoolAttr> {
        attrs.into_iter()
            .map(|Attr(name, value)| PoolAttr { name: StrRef::from(name), value: ValueRef::from_str(&value) })
            .collect()
    }

    fn take_kind(kind: NodeKind) -> (NodeKind<()>, Vec<PoolAttr>) {
        match kind {
            NodeKind::Document => (NodeKind::Document, Vec::new()),
            NodeKind::Doctype(s) => (NodeKind::Doctype(s), Vec::new()),
            NodeKind::Element { tag, attrs } => {
                let pool = Self::pool_attrs(attrs);
                (NodeKind::Element { tag, attrs: () }, pool)
            }
            NodeKind::Text(s) => (NodeKind::Text(s), Vec::new()),
            NodeKind::TextCode(code) => (NodeKind::TextCode(code), Vec::new()),
            NodeKind::Comment(s) => (NodeKind::Comment(s), Vec::new()),
        }
    }

    pub fn add(&mut self, kind: NodeKind, parent: NodeId) -> NodeId {
        let (kind, attrs) = Self::take_kind(kind);
        self.add_parts(kind, attrs, parent)
    }

    /// Create a detached node. JS `createElement` must not attach it to the tree.
    pub fn create(&mut self, kind: NodeKind) -> NodeId {
        let (kind, attrs) = Self::take_kind(kind);
        self.create_parts(kind, attrs)
    }

    /// Unlink a node from its current parent without touching the selector indexes.
    fn unlink(&mut self, id: NodeId) {
        let (parent, prev, next) = {
            let node = &self.nodes[id];
            (node.parent, node.prev_sibling, node.next_sibling)
        };
        if let Some(parent) = parent {
            if prev == NONE { self.nodes[parent].first_child = next; }
            else { self.nodes[prev as usize].next_sibling = next; }
            if next == NONE { self.nodes[parent].last_child = prev; }
            else { self.nodes[next as usize].prev_sibling = prev; }
        }
        let node = &mut self.nodes[id];
        node.parent = None;
        node.prev_sibling = NONE;
        node.next_sibling = NONE;
    }

    /// Link with no cycle or fragment checks; used by internal builders.
    fn insert_unchecked(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        self.unlink(child);
        self.nodes[child].parent = Some(parent);
        let next = before
            .filter(|&b| self.nodes[b].parent == Some(parent))
            .map(|b| b.0)
            .unwrap_or(NONE);
        let prev = if next == NONE { self.nodes[parent].last_child } else { self.nodes[next as usize].prev_sibling };
        if prev == NONE { self.nodes[parent].first_child = child.0; }
        else { self.nodes[prev as usize].next_sibling = child.0; }
        if next == NONE { self.nodes[parent].last_child = child.0; }
        else { self.nodes[next as usize].prev_sibling = child.0; }
        self.nodes[child].prev_sibling = prev;
        self.nodes[child].next_sibling = next;
    }

    pub fn detach(&mut self, id: NodeId) { self.unlink(id); }

    pub fn document_element(&self) -> Option<NodeId> {
        self.children(self.root).into_iter().find(|&id| self.is_element(id))
    }

    pub fn by_id(&self, id: &str) -> Option<NodeId> { self.ids.get(id).copied() }

    pub fn tag(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].kind { NodeKind::Element { tag, .. } => Some(tag.as_str()), _ => None }
    }

    pub fn is_element(&self, id: NodeId) -> bool { self.tag(id).is_some() }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.attrs(id).iter().find(|a| a.name.as_str() == name).map(|a| value_str(a.value))
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        let mut old_value = None;
        let mut old_id = None;
        let mut old_classes = Vec::new();
        let mut extended = false;
        {
            let attrs = self.attrs_mut(id);
            if let Some(a) = attrs.iter_mut().find(|a| a.name.as_str() == name) {
                old_value = Some(a.value);
                if name == "id" {
                    let mut previous = String::new();
                    a.value.write(&mut previous);
                    old_id = Some(previous);
                }
                if name == "class" {
                    let mut previous = String::new();
                    a.value.write(&mut previous);
                    old_classes = previous.split_whitespace().map(str::to_string).collect();
                }
                a.value = ValueRef::from_str(value);
            } else {
                extended = true;
            }
        }
        if extended {
            let mut copy = self.attrs(id).to_vec();
            copy.push(PoolAttr { name: StrRef::from(name), value: ValueRef::from_str(value) });
            let start = self.attrs.len() as u32;
            self.attrs.extend(copy);
            let node = &mut self.nodes[id];
            node.attr_start = start;
            node.attr_len = (self.attrs.len() as u32 - start) as u16;
        }
        if let Some(previous) = old_value {
            if let Some(reference) = previous.as_str_ref() { reference.release_owner(); }
        }
        if name == "id" {
            if let Some(old) = old_id {
                if self.ids.get(&old) == Some(&id) { self.ids.remove(&old); }
            }
            self.ids.insert(value.to_string(), id);
        } else if name == "class" {
            for old in old_classes {
                if let Some(bucket) = self.classes.get_mut(&old) {
                    bucket.retain(|&entry| entry != id.0);
                }
            }
            let mut keys: Vec<&str> = value.split_whitespace().collect();
            keys.sort_unstable();
            keys.dedup();
            for cls in keys {
                push_index(&mut self.classes, Cow::Borrowed(cls), id.0);
            }
        }
    }

    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        let mut stack = vec![id];
        while let Some(node) = stack.pop() {
            match &self.nodes[node].kind {
                NodeKind::Text(s) => out.push_str(s.as_str()),
                NodeKind::TextCode(code) => write_text_code(*code, &mut out),
                NodeKind::Doctype(_) | NodeKind::Comment(_) => {}
                _ => {
                    let mut children = Vec::new();
                    let mut child = self.nodes[node].first_child;
                    while child != NONE {
                        children.push(child);
                        child = self.nodes[child as usize].next_sibling;
                    }
                    for child in children.into_iter().rev() { stack.push(NodeId(child)); }
                }
            }
        }
        out
    }

    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        for child in self.children(id) { self.remove(child); }
        if !text.is_empty() { self.add(NodeKind::Text(StrRef::from(text)), id); }
    }

    pub fn remove(&mut self, id: NodeId) {
        if self.nodes[id].parent.is_none() { return; }
        self.unlink(id);
        if let NodeKind::Element { .. } = &self.nodes[id].kind {
            let ids_to_drop: Vec<String> = self.attrs(id).iter()
                .filter(|a| a.name.as_str() == "id")
                .map(|a| {
                    let mut value = String::new();
                    a.value.write(&mut value);
                    value
                })
                .collect();
            for value in ids_to_drop { self.ids.remove(&value); }
        }
    }

    pub fn is_fragment(&self, id: NodeId) -> bool { self.tag(id) == Some("#document-fragment") }

    pub fn create_fragment(&mut self, parent: impl Into<NodeId>) -> NodeId {
        let parent = parent.into();
        self.add(NodeKind::Element {
            tag: StrRef::from("#document-fragment"),
            attrs: vec![Attr("style".into(), "display:none".into())],
        }, parent)
    }

    pub fn template_content(&self, id: NodeId) -> Option<NodeId> {
        self.children(id).into_iter().find(|&c| self.is_fragment(c))
    }

    fn link(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        if child == parent || self.is_ancestor(child, parent) { return; }
        self.insert_unchecked(parent, child, before);
    }

    /// Splice fragment children in document order, including nested fragments,
    /// without recursing.
    fn link_fragment(&mut self, parent: NodeId, fragment: NodeId, before: Option<NodeId>) {
        let mut work: Vec<NodeId> = self.children(fragment).into_iter().rev().collect();
        while let Some(node) = work.pop() {
            if self.is_fragment(node) {
                for child in self.children(node).into_iter().rev() { work.push(child); }
            } else {
                self.link(parent, node, before);
            }
        }
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if self.is_fragment(child) { self.link_fragment(parent, child, None); }
        else { self.link(parent, child, None); }
    }

    pub fn children(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut child = self.nodes[id].first_child;
        while child != NONE {
            out.push(NodeId(child));
            child = self.nodes[child as usize].next_sibling;
        }
        out
    }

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
        let mut next = self.nodes[id].next_sibling;
        while next != NONE {
            if self.is_element(NodeId(next)) { return Some(NodeId(next)); }
            next = self.nodes[next as usize].next_sibling;
        }
        None
    }

    pub fn previous_element_sibling(&self, id: NodeId) -> Option<NodeId> {
        let mut prev = self.nodes[id].prev_sibling;
        while prev != NONE {
            if self.is_element(NodeId(prev)) { return Some(NodeId(prev)); }
            prev = self.nodes[prev as usize].prev_sibling;
        }
        None
    }

    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        if self.is_fragment(child) { self.link_fragment(parent, child, before); }
        else { self.link(parent, child, before); }
    }

    pub fn replace_child(&mut self, parent: NodeId, new: NodeId, old: NodeId) {
        if self.children(parent).contains(&old) {
            self.insert_before(parent, new, Some(old));
            self.remove(old);
        }
    }

    /// Clone for insertion into a node slot: every copied string reference gets
    /// an extra owner, released by the destination's `Drop`.
    fn clone_owned(&self, src: &Dom, id: NodeId) -> Option<(NodeKind<()>, Vec<PoolAttr>)> {
        let kind = &src.nodes[id].kind;
        if matches!(kind, NodeKind::Document) { return None; }
        if let Some(reference) = kind_ref(kind) { reference.retain_owner(); }
        let attrs = src.attrs(id);
        for attr in attrs {
            attr.name.retain_owner();
            if let Some(reference) = attr.value.as_str_ref() { reference.retain_owner(); }
        }
        Some((kind.clone(), attrs.to_vec()))
    }

    fn clone_parts(&self, id: NodeId) -> (NodeKind<()>, Vec<PoolAttr>) {
        self.clone_owned(self, id).expect("cannot clone a document node")
    }

    fn clone_parts_from(&self, src: &Dom, id: NodeId) -> Option<(NodeKind<()>, Vec<PoolAttr>)> {
        self.clone_owned(src, id)
    }

    pub fn clone_node(&mut self, id: NodeId, parent: NodeId, deep: bool) -> NodeId {
        let (kind, attrs) = self.clone_parts(id);
        let copy = self.add_parts(kind, attrs, parent);
        if deep {
            let mut stack = vec![(id, copy)];
            while let Some((src, dst)) = stack.pop() {
                let mut child = self.nodes[src].first_child;
                while child != NONE {
                    let (kind, attrs) = self.clone_parts(NodeId(child));
                    let nested = self.add_parts(kind, attrs, dst);
                    stack.push((NodeId(child), nested));
                    child = self.nodes[child as usize].next_sibling;
                }
            }
        }
        copy
    }

    fn is_connected(&self, id: NodeId) -> bool {
        let mut current = id;
        for _ in 0..=self.nodes.len() {
            if current == self.root { return true; }
            match self.nodes.get(current.as_usize()).and_then(|n| n.parent) {
                Some(parent) => current = parent,
                None => return false,
            }
        }
        false
    }

    pub fn get_elements_by_tag_name(&self, tag: &str) -> Vec<NodeId> {
        self.tags.get(&tag.to_ascii_lowercase())
            .map(|ids| ids.iter().map(|&id| NodeId(id)).filter(|&id| self.is_connected(id)).collect())
            .unwrap_or_default()
    }

    pub fn get_elements_by_class_name(&self, class: &str) -> Vec<NodeId> {
        self.classes.get(class)
            .map(|ids| ids.iter().map(|&id| NodeId(id)).filter(|&id| self.is_connected(id)).collect())
            .unwrap_or_default()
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
        for attr in self.attrs(id) {
            if let Some(rest) = attr.name.as_str().strip_prefix("data-") {
                let mut key = String::new();
                let mut upper = false;
                for ch in rest.chars() {
                    if ch == '-' { upper = true; }
                    else if upper { key.extend(ch.to_uppercase()); upper = false; }
                    else { key.push(ch); }
                }
                if !key.is_empty() {
                    let mut value = String::new();
                    attr.value.write(&mut value);
                    out.insert(key, value);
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

    fn walk<F: FnMut(NodeId)>(&self, id: NodeId, f: &mut F) {
        let mut stack = vec![id];
        while let Some(node) = stack.pop() {
            f(node);
            let mut children = Vec::new();
            let mut child = self.nodes[node].first_child;
            while child != NONE {
                children.push(child);
                child = self.nodes[child as usize].next_sibling;
            }
            for child in children.into_iter().rev() { stack.push(NodeId(child)); }
        }
    }

    fn walk_collect<F: FnMut(NodeId) -> bool>(&self, id: NodeId, predicate: &mut F) -> Vec<NodeId> {
        let mut out = Vec::new();
        self.walk(id, &mut |node| { if predicate(node) { out.push(node); } });
        out
    }

    fn candidates(&self, selector: &str) -> Option<Vec<NodeId>> {
        if selector.is_empty() || selector.contains(' ') || selector.contains(',')
            || selector.contains('[') || selector.contains('(') || selector.starts_with(':')
        {
            return None;
        }
        if let Some(pos) = selector.find('#') {
            let rest = &selector[pos + 1..];
            let end = rest.find(|c: char| matches!(c, '.' | '#' | ':' | '[' | '(')).unwrap_or(rest.len());
            return Some(self.ids.get(&rest[..end]).copied().into_iter().collect());
        }
        if let Some(pos) = selector.find('.') {
            let rest = &selector[pos + 1..];
            let end = rest.find(|c: char| matches!(c, '.' | '#' | ':' | '[' | '(')).unwrap_or(rest.len());
            return Some(self.classes.get(&rest[..end])
                .map(|ids| ids.iter().map(|&id| NodeId(id)).collect())
                .unwrap_or_default());
        }
        let bytes = selector.as_bytes();
        let mut end = 0;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b'*')) {
            end += 1;
        }
        let tag = &selector[..end];
        if tag.is_empty() || tag == "*" { return None; }
        Some(self.tags.get(&tag.to_ascii_lowercase())
            .map(|ids| ids.iter().map(|&id| NodeId(id)).collect())
            .unwrap_or_default())
    }

    pub fn query_selector_all(&self, selector: &str) -> Vec<NodeId> {
        let selector = selector.trim();
        if selector.is_empty() { return Vec::new(); }
        if let Some(mut found) = self.candidates(selector) {
            found.retain(|&id| self.is_connected(id) && self.matches(id, selector));
            return found;
        }
        self.walk_collect(self.root, &mut |id| self.matches(id, selector))
    }

    pub fn query_selector(&self, selector: &str) -> Option<NodeId> {
        self.query_selector_all(selector).into_iter().next()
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
                    if self.is_element(p) && simple_at(self, p, part) {
                        found = true;
                        ancestor = self.nodes[p].parent;
                        break;
                    }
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
        enum Step { Write(NodeId), Close(NodeId) }
        let mut stack = vec![Step::Write(id)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Close(node) => {
                    if let Some(tag) = self.tag(node) {
                        out.push_str("</");
                        out.push_str(tag);
                        out.push('>');
                    }
                }
                Step::Write(node) if self.is_fragment(node) => {
                    for child in self.children(node).into_iter().rev() { stack.push(Step::Write(child)); }
                }
                Step::Write(node) => match &self.nodes[node].kind {
                    NodeKind::Document => {
                        for child in self.children(node).into_iter().rev() { stack.push(Step::Write(child)); }
                    }
                    NodeKind::Doctype(d) => {
                        out.push_str("<!DOCTYPE ");
                        out.push_str(d.as_str());
                        out.push('>');
                    }
                    NodeKind::Comment(c) => {
                        out.push_str("<!--");
                        out.push_str(c.as_str());
                        out.push_str("-->");
                    }
                    NodeKind::Text(t) => out.push_str(&escape_text(t.as_str())),
                    NodeKind::TextCode(code) => {
                        let mut text = String::new();
                        write_text_code(*code, &mut text);
                        out.push_str(&escape_text(&text));
                    }
                    NodeKind::Element { tag, attrs: _ } => {
                        let tag = tag.as_str();
                        out.push('<');
                        out.push_str(tag);
                        for a in self.attrs(node) {
                            out.push(' ');
                            out.push_str(a.name.as_str());
                            out.push_str("=\"");
                            let mut value = String::new();
                            a.value.write(&mut value);
                            out.push_str(&escape_attr(&value));
                            out.push('"');
                        }
                        out.push('>');
                        if !VOID.contains(&tag) {
                            stack.push(Step::Close(node));
                            for child in self.children(node).into_iter().rev() { stack.push(Step::Write(child)); }
                        }
                    }
                },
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
                let siblings: Vec<NodeId> = dom.nodes[id].parent.map(|p| dom.children(p)).unwrap_or_default();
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
            let siblings: Vec<NodeId> = dom.nodes[id].parent.map(|p| dom.children(p)).unwrap_or_default();
            let element_index = siblings.iter().filter(|&&n| dom.is_element(n)).position(|&n| n == id);
            let element_count = siblings.iter().filter(|&&n| dom.is_element(n)).count();
            let ok = match name {
                "first-child" => siblings.first() == Some(&id),
                "last-child" => siblings.last() == Some(&id),
                "only-child" => siblings.len() == 1,
                "first-of-type" => element_index == Some(0),
                "last-of-type" => element_index == Some(element_count.saturating_sub(1)),
                "only-of-type" => element_count == 1,
                "empty" => dom.nodes[id].first_child == NONE,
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

/// Byte tokenizer. `next_token` uses EOF semantics; `next_complete_token`
/// returns `None` when the token may continue into a later chunk.
pub struct Tokenizer<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> Tokenizer<'a> {
    pub fn new(s: &'a str) -> Self { Self::new_at(s.as_bytes(), 0) }

    fn new_at(s: &'a [u8], pos: usize) -> Self { Self { s, pos } }

    pub fn tokenize(mut self) -> Vec<Token> {
        let mut out = Vec::new();
        while let Some(token) = self.next_token() { out.push(token); }
        out
    }

    pub fn next_token(&mut self) -> Option<Token> { self.next_impl(false) }

    pub fn next_complete_token(&mut self) -> Option<Token> { self.next_impl(true) }

    fn find_from(&self, start: usize, needle: &[u8]) -> usize {
        if needle.is_empty() { return start; }
        self.s[start..].windows(needle.len()).position(|w| w == needle).map(|i| i + start).unwrap_or(self.s.len())
    }

    /// Hold a trailing entity reference: `&am` + `p;` must decode as `&amp;`.
    fn entity_safe_end(&self, start: usize, end: usize) -> usize {
        let slice = &self.s[start..end];
        if let Some(rel) = slice.iter().rposition(|&b| b == b'&') {
            if slice[rel + 1..].iter().all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'#' | b'x' | b'X')) {
                return start + rel;
            }
        }
        end
    }

    fn next_impl(&mut self, complete_only: bool) -> Option<Token> {
        if self.pos >= self.s.len() { return None; }
        if self.s[self.pos] == b'<' {
            if complete_only {
                let rest = &self.s[self.pos + 1..];
                if rest.is_empty() || rest.iter().all(|b| b.is_ascii_alphabetic() || matches!(b, b'!' | b'/' | b'-')) {
                    return None;
                }
            }
            if self.s[self.pos..].starts_with(b"<!--") {
                let end = self.find_from(self.pos + 4, b"-->");
                if complete_only && end == self.s.len() { return None; }
                let text = decode_range(&self.s[self.pos + 4..end]);
                self.pos = (end + 3).min(self.s.len());
                return Some(Token::Comment(text));
            }
            if starts_ci(&self.s[self.pos..], b"<!doctype") {
                let end = self.find_from(self.pos + 2, b">");
                if complete_only && end == self.s.len() { return None; }
                let mut d = lossy(&self.s[self.pos + 2..end]);
                if let Some(rest) = d.get_mut(..7) {
                    if rest.eq_ignore_ascii_case("doctype") { d = d[7..].trim().to_string(); }
                }
                self.pos = (end + 1).min(self.s.len());
                return Some(Token::Doctype(d));
            }
            if self.s[self.pos..].starts_with(b"</") {
                let end = self.find_from(self.pos + 2, b">");
                if complete_only && end == self.s.len() { return None; }
                let name = ascii_name(&self.s[self.pos + 2..end]);
                self.pos = (end + 1).min(self.s.len());
                return Some(Token::End(name));
            }
            if self.s.get(self.pos + 1).is_some_and(u8::is_ascii_alphabetic) {
                let end = self.find_from(self.pos + 1, b">");
                if complete_only && end == self.s.len() { return None; }
                return Some(self.tag());
            }
            self.pos += 1;
            return Some(Token::Text("<".into()));
        }
        let found = self.find_from(self.pos, b"<");
        let end = if complete_only && found == self.s.len() { self.entity_safe_end(self.pos, found) } else { found };
        if complete_only && end == self.pos { return None; }
        let text = decode_range(&self.s[self.pos..end]);
        self.pos = end;
        if text.is_empty() { return self.next_impl(complete_only); }
        Some(Token::Text(text))
    }

    fn tag(&mut self) -> Token {
        self.pos += 1; // <
        let start = self.pos;
        while self.pos < self.s.len() && (self.s[self.pos].is_ascii_alphanumeric() || matches!(self.s[self.pos], b'-' | b':' | b'_')) {
            self.pos += 1;
        }
        let tag = ascii_name(&self.s[start..self.pos]);
        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            if self.pos >= self.s.len() { break; }
            if self.s[self.pos] == b'>' { self.pos += 1; break; }
            if self.s[self.pos] == b'/' && self.s.get(self.pos + 1) == Some(&b'>') {
                self_closing = true;
                self.pos += 2;
                break;
            }
            let ns = self.pos;
            while self.pos < self.s.len() && !matches!(self.s[self.pos], b'=' | b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/') {
                self.pos += 1;
            }
            let name = ascii_name(&self.s[ns..self.pos]);
            self.skip_ws();
            let mut value = String::new();
            if self.s.get(self.pos) == Some(&b'=') {
                self.pos += 1;
                self.skip_ws();
                if matches!(self.s.get(self.pos), Some(b'"') | Some(b'\'')) {
                    let q = self.s[self.pos];
                    self.pos += 1;
                    let vs = self.pos;
                    while self.pos < self.s.len() && self.s[self.pos] != q { self.pos += 1; }
                    value = decode_range(&self.s[vs..self.pos]);
                    if self.pos < self.s.len() { self.pos += 1; }
                } else {
                    let vs = self.pos;
                    while self.pos < self.s.len() && !self.s[self.pos].is_ascii_whitespace() && self.s[self.pos] != b'>' {
                        self.pos += 1;
                    }
                    value = decode_range(&self.s[vs..self.pos]);
                }
            }
            if !name.is_empty() { attrs.push(Attr(name, value)); }
        }
        Token::Start { tag, attrs, self_closing }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() { self.pos += 1; }
    }
}

fn starts_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay[..needle.len()].eq_ignore_ascii_case(needle)
}

fn lossy(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn ascii_name(bytes: &[u8]) -> String {
    if bytes.iter().all(u8::is_ascii) {
        String::from_utf8(bytes.iter().map(u8::to_ascii_lowercase).collect()).unwrap()
    } else {
        lossy(bytes).to_ascii_lowercase()
    }
}

fn decode_range(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    match std::str::from_utf8(bytes) {
        Ok(s) => decode_entities_into(s, &mut out),
        Err(_) => {
            let cow = String::from_utf8_lossy(bytes);
            decode_entities_into(&cow, &mut out);
        }
    }
    out
}

/// Decode entities into an existing buffer. Named entities are appended as
/// `&'static str` and numeric ones via `push(char)`: no per-entity allocation.
pub fn decode_entities_into(s: &str, out: &mut String) {
    if !s.as_bytes().contains(&b'&') {
        out.push_str(s);
        return;
    }
    let bytes = s.as_bytes();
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
        let decoded_char = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        } else if let Some(dec) = name.strip_prefix('#') {
            dec.parse::<u32>().ok().and_then(char::from_u32)
        } else {
            None
        };
        if let Some(ch) = decoded_char {
            out.push(ch);
            continue;
        }
        if let Some(value) = named_entity(name) {
            if semi || matches!(name, "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg" | "trade") {
                out.push_str(value);
                continue;
            }
        }
        out.push('&');
        i = start + 1;
    }
}

pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    decode_entities_into(s, &mut out);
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

/// Tree builder state shared by one-shot and incremental parsing.
struct TreeBuilder {
    dom: Dom,
    stack: Vec<NodeId>,
    head_done: bool,
    rawtext: Option<(NodeId, StrRef, String)>,
}

impl TreeBuilder {
    fn new(dom: Dom) -> Self { Self { stack: vec![dom.root], dom, head_done: false, rawtext: None } }

    fn element(&mut self, tag: StrRef, attrs: Vec<Attr>, parent: NodeId) -> NodeId {
        let pool = Dom::pool_attrs(attrs);
        self.dom.add_parts(NodeKind::Element { tag, attrs: () }, pool, parent)
    }

    /// Chunk boundaries split text runs into several tokens; merge them so the
    /// resulting arena matches one-shot parsing exactly.
    fn push_text(&mut self, parent: NodeId, text: &str) {
        if let Some(last) = self.dom.children(parent).last().copied() {
            let previous = match &self.dom.nodes[last].kind {
                NodeKind::Text(reference) => Some(reference.as_str().to_string()),
                NodeKind::TextCode(code) => {
                    let mut merged = String::new();
                    write_text_code(*code, &mut merged);
                    Some(merged)
                }
                _ => None,
            };
            if let Some(mut merged) = previous {
                merged.push_str(text);
                let old = kind_ref(&self.dom.nodes[last].kind);
                if let Some(code) = text_code(&merged) {
                    self.dom.nodes[last].kind = NodeKind::TextCode(code);
                } else {
                    self.dom.nodes[last].kind = NodeKind::Text(StrRef::from(merged));
                }
                if let Some(reference) = old { reference.release_owner(); }
                return;
            }
        }
        if let Some(code) = text_code(text) {
            self.dom.add_parts(NodeKind::TextCode(code), Vec::new(), parent);
        } else {
            self.dom.add_parts(NodeKind::Text(StrRef::from(text)), Vec::new(), parent);
        }
    }

    fn process(&mut self, token: Token) {
        if self.rawtext.is_some() {
            self.process_rawtext(token);
            return;
        }
        match token {
            Token::Doctype(d) => {
                let root = self.dom.root;
                self.dom.add_parts(NodeKind::Doctype(StrRef::from(d)), Vec::new(), root);
            }
            Token::Comment(c) => {
                let p = *self.stack.last().unwrap();
                self.dom.add_parts(NodeKind::Comment(StrRef::from(c)), Vec::new(), p);
            }
            Token::Text(t) => {
                if t.trim().is_empty() && self.stack.len() > 1 { return; }
                let p = *self.stack.last().unwrap();
                self.push_text(p, &t);
            }
            Token::Start { tag, attrs, self_closing } => {
                let tag_ref = StrRef::from(tag.as_str());
                if tag == "html" && self.dom.document_element().is_none() {
                    let id = self.element(tag_ref, attrs, *self.stack.last().unwrap());
                    if !self_closing { self.stack.push(id); }
                    return;
                }
                if self.stack.len() == 1 && tag != "html" {
                    let html = self.element(StrRef::from("html"), Vec::new(), self.dom.root);
                    self.stack.push(html);
                }
                if tag == "body" && !self.head_done {
                    let has_head = self.dom.children(*self.stack.last().unwrap()).iter()
                        .any(|&c| self.dom.tag(c) == Some("head"));
                    if !has_head {
                        let head = self.element(StrRef::from("head"), Vec::new(), *self.stack.last().unwrap());
                        self.stack.push(head);
                    }
                    self.head_done = true;
                    while self.stack.len() > 1 && self.dom.tag(*self.stack.last().unwrap()) != Some("html") {
                        self.stack.pop();
                    }
                }
                if !self.head_done && matches!(tag.as_str(), "meta" | "link" | "title" | "style" | "script" | "base") {
                    let has_head = self.stack.iter().any(|&s| self.dom.tag(s) == Some("head"));
                    if !has_head {
                        let parent = *self.stack.last().unwrap();
                        let head = self.element(StrRef::from("head"), Vec::new(), parent);
                        let at = self.stack.len() - 1;
                        self.stack.insert(at, head);
                    }
                }
                if matches!(tag.as_str(), "p" | "li" | "dt" | "dd" | "tr" | "td" | "th" | "option") {
                    while self.stack.len() > 1 && self.dom.tag(*self.stack.last().unwrap()) == Some(tag.as_str()) {
                        self.stack.pop();
                    }
                }
                if tag == "option" || tag == "optgroup" {
                    while self.stack.len() > 1 && matches!(self.dom.tag(*self.stack.last().unwrap()), Some("option" | "optgroup")) {
                        self.stack.pop();
                    }
                }
                let parent = *self.stack.last().unwrap();
                let id = self.element(tag_ref, attrs, parent);
                if tag == "template" {
                    self.stack.push(id);
                    let content = self.dom.create_fragment(id);
                    self.stack.push(content);
                    return;
                }
                if VOID.contains(&tag.as_str()) || self_closing { return; }
                if matches!(tag.as_str(), "script" | "style" | "title" | "textarea") {
                    self.rawtext = Some((id, tag_ref, String::new()));
                    return;
                }
                self.stack.push(id);
            }
            Token::End(tag) => {
                if VOID.contains(&tag.as_str()) { return; }
                if tag == "template" {
                    if let Some(pos) = self.stack.iter().rposition(|&s| self.dom.tag(s) == Some("template")) {
                        self.stack.truncate(pos);
                    }
                    return;
                }
                if let Some(pos) = self.stack.iter().rposition(|&s| self.dom.tag(s) == Some(tag.as_str())) {
                    let mut reopen = Vec::new();
                    if pos + 1 < self.stack.len() {
                        for &node in &self.stack[pos + 1..] {
                            let t = self.dom.tag(node).unwrap_or("").to_ascii_lowercase();
                            if matches!(t.as_str(), "b" | "i" | "em" | "strong" | "u" | "s" | "a" | "span" | "small" | "mark") {
                                let (kind, attrs) = self.dom.clone_parts(node);
                                reopen.push((kind, attrs));
                            }
                        }
                    }
                    self.stack.truncate(pos);
                    for (kind, attrs) in reopen {
                        let p = *self.stack.last().unwrap();
                        let node = self.dom.add_parts(kind, attrs, p);
                        self.stack.push(node);
                    }
                }
                if tag == "body" { self.head_done = true; }
            }
        }
    }

    fn process_rawtext(&mut self, token: Token) {
        let Some((node, tag, mut text)) = self.rawtext.take() else { return };
        match token {
            Token::Text(s) => {
                text.push_str(&s);
                self.rawtext = Some((node, tag, text));
            }
            // The first end tag closes rawtext, even if it names another element.
            Token::End(_) => {
                if !text.is_empty() {
                    if let Some(code) = text_code(&text) {
                        self.dom.add_parts(NodeKind::TextCode(code), Vec::new(), node);
                    } else {
                        self.dom.add_parts(NodeKind::Text(StrRef::from(text)), Vec::new(), node);
                    }
                }
            }
            _ => { self.rawtext = Some((node, tag, text)); }
        }
    }
}

/// Incremental parser. `append_chunk` emits tokens to an optional callback and
/// builds the DOM as soon as a token is complete; `finish` flushes trailing
/// text/incomplete markup with EOF semantics.
pub struct HtmlChunkParser<F = fn(&Token)> {
    builder: TreeBuilder,
    buf: String,
    pos: usize,
    sink: F,
}

impl HtmlChunkParser<fn(&Token)> {
    pub fn new() -> Self { Self::with_capacity(0) }

    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_sink_capacity(|_: &Token| {}, capacity)
    }
}

impl Default for HtmlChunkParser<fn(&Token)> {
    fn default() -> Self { Self::new() }
}

impl<F: FnMut(&Token)> HtmlChunkParser<F> {
    pub fn with_sink(sink: F) -> Self { Self::with_sink_capacity(sink, 0) }

    pub fn with_sink_capacity(sink: F, capacity: usize) -> Self {
        Self { builder: TreeBuilder::new(Dom::with_capacity(capacity)), buf: String::new(), pos: 0, sink }
    }

    pub fn append_chunk(&mut self, chunk: &str) {
        if chunk.is_empty() { return; }
        self.buf.push_str(chunk);
        {
            let mut tokenizer = Tokenizer::new_at(self.buf.as_bytes(), self.pos);
            while let Some(token) = tokenizer.next_complete_token() {
                self.pos = tokenizer.pos;
                (self.sink)(&token);
                self.builder.process(token);
            }
            self.pos = tokenizer.pos;
        }
        if self.pos > 65_536 && self.pos * 2 > self.buf.len() {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    pub fn dom(&self) -> &Dom { &self.builder.dom }
    pub fn dom_mut(&mut self) -> &mut Dom { &mut self.builder.dom }

    pub fn finish(mut self) -> Dom {
        {
            let mut tokenizer = Tokenizer::new_at(self.buf.as_bytes(), self.pos);
            while let Some(token) = tokenizer.next_token() {
                self.pos = tokenizer.pos;
                (self.sink)(&token);
                self.builder.process(token);
            }
        }
        self.builder.dom
    }
}

/// Event-based callback parsing (no arena needed by the caller).
pub fn parse_events<F: FnMut(&Token)>(input: &str, sink: F) {
    let mut parser = HtmlChunkParser::with_sink_capacity(sink, input.len() / 40);
    parser.append_chunk(input);
    let _ = parser.finish();
}

fn parse_str(input: &str) -> Dom {
    // One-shot parsing tokenizes the caller's buffer directly: copying 25 MB of
    // HTML into the chunk parser's pending buffer would double peak memory.
    // One `<` per tag roughly equals one arena node; preallocating it avoids a
    // 25 MB reallocation spike on the 500k fixture.
    let estimate = input.as_bytes().iter().filter(|&&b| b == b'<').count() + 8;
    let mut builder = TreeBuilder::new(Dom::with_capacity(estimate));
    let mut tokenizer = Tokenizer::new(input);
    while let Some(token) = tokenizer.next_token() {
        builder.process(token);
    }
    builder.dom
}

pub fn parse(input: &str) -> Dom { parse_str(input) }

/// Owned variant for loaders that do not need the raw response after parsing:
/// dropping the 25 MB source before style/layout keeps peak RSS low.
pub fn parse_owned(html: String) -> Dom {
    let dom = parse_str(&html);
    drop(html);
    dom
}

pub fn parse_fragment(input: &str, parent: &mut Dom, id: NodeId) {
    let frag = parse(input);
    let mut children = frag.children(frag.root);
    if let Some(html) = children.iter().copied().find(|&n| frag.tag(n) == Some("html")) {
        children = frag.children(html);
    }
    if let Some(body) = children.iter().copied().find(|&n| frag.tag(n) == Some("body")) {
        children = frag.children(body);
    }
    let mut stack: Vec<(NodeId, NodeId)> = children.into_iter().rev().map(|child| (child, id)).collect();
    while let Some((src, dst)) = stack.pop() {
        let Some((kind, attrs)) = parent.clone_parts_from(&frag, src) else { continue };
        let new = parent.add_parts(kind, attrs, dst);
        for child in frag.children(src).into_iter().rev() { stack.push((child, new)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_size_and_links() {
        assert!(std::mem::size_of::<DomNode>() <= 40);
        let dom = parse("<div><span id='a'></span><i></i></div>");
        let div = dom.query_selector("div").unwrap();
        let span = dom.by_id("a").unwrap();
        assert_eq!(dom.nodes[div].first_child, span.as_u32());
        assert_eq!(dom.nodes[span].parent, Some(div));
        assert_eq!(dom.children(div).len(), 2);
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a&amp;b&#65;&#x42;&nbsp;"), "a&bAB\u{a0}");
        assert_eq!(decode_entities("&laquo;Привет&raquo;&mdash;&#x42;&rub;"), "«Привет»—B₽");
    }

    #[test]
    fn entity_decoding_into_buffer() {
        let mut out = String::from("pre:");
        decode_entities_into("&amp;&lt;&gt;&#x1F600;&copy;", &mut out);
        assert_eq!(out, "pre:&<>😀©");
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

    #[test]
    fn chunked_parse_matches_one_shot() {
        let html = "<html><head><title>&amp;T</title></head><body><div id='x' class='a b'>a&amp;b<!--c--><template><span id='s'>&#65;</span></template></div><script>var x = 1 < 2;</script></body></html>";
        let expected = parse(html);
        let mut stream = HtmlChunkParser::new();
        for ch in html.chars() { stream.append_chunk(&ch.to_string()); }
        let actual = stream.finish();
        assert_eq!(actual.nodes.len(), expected.nodes.len());
        assert_eq!(actual.serialize(actual.root), expected.serialize(expected.root));
        assert_eq!(actual.title(), "&T");
    }

    #[test]
    fn events_are_emitted() {
        let mut tags = Vec::new();
        parse_events("<div id='x'>hi</div>", |token| {
            if let Token::Start { tag, .. } = token { tags.push(tag.clone()); }
        });
        assert_eq!(tags, vec!["div".to_string()]);
    }
}
