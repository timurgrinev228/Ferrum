//! JavaScript interpreter: values, scopes, functions, builtins and DOM bindings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use ferrum_css::{ComputedStyle, Stylesheet, compute as compute_style, parse_declarations_public};
use ferrum_html::{Dom, NodeId, parse_fragment};

use crate::ast::*;

pub type NativeFn = Rc<dyn Fn(&mut Interp, &[Value], Value) -> Result<Value, Value>>;

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Object(Rc<RefCell<JsObject>>),
    Func(Rc<Function>),
    Native(NativeFn),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjKind {
    Plain, Array, Dom(NodeId), Style(NodeId), ClassList(NodeId),
    Document, Window, Console, Math, Location, Event, CanvasCtx(NodeId),
}

pub struct JsObject { pub kind: ObjKind, pub props: HashMap<String, Value> }
impl JsObject {
    fn new(kind: ObjKind) -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self { kind, props: HashMap::new() }))
    }
}

pub struct Function { pub name: Option<String>, pub params: Vec<String>, pub body: Vec<Stmt>, pub env: EnvRef }

pub type EnvRef = Rc<RefCell<Env>>;
pub struct Env { vars: HashMap<String, Value>, parent: Option<EnvRef> }
impl Env {
    pub fn new(parent: Option<EnvRef>) -> EnvRef {
        Rc::new(RefCell::new(Self { vars: HashMap::new(), parent }))
    }
    fn get(&self, name: &str) -> Option<Value> {
        self.vars.get(name).cloned().or_else(|| self.parent.as_ref().and_then(|p| p.borrow().get(name)))
    }
    fn set(&mut self, name: &str, v: Value) {
        if self.vars.contains_key(name) { self.vars.insert(name.into(), v); return; }
        let mut cur = self.parent.clone();
        while let Some(p) = cur {
            let (found, next) = {
                let b = p.borrow();
                (b.vars.contains_key(name), b.parent.clone())
            };
            if found { p.borrow_mut().vars.insert(name.into(), v); return; }
            cur = next;
        }
        self.vars.insert(name.into(), v);
    }
    fn define(&mut self, name: &str, v: Value) { self.vars.insert(name.into(), v); }
}

enum Flow { Normal, Return(Value), Break, Continue, Throw(Value) }

#[derive(Clone, Default)]
struct MutationOptions { child_list: bool, attributes: bool, character_data: bool, subtree: bool }
#[derive(Clone)]
struct MutationRecord {
    kind: String,
    target: NodeId,
    attribute_name: String,
    old_value: String,
    new_value: String,
    added: Vec<NodeId>,
    removed: Vec<NodeId>,
}
struct MutationWatcher { id: u64, target: NodeId, options: MutationOptions, callback: Value }
struct ResizeWatcher { id: u64, target: NodeId, callback: Value, last: (f64, f64) }

#[derive(Clone, Debug, PartialEq)]
pub enum CanvasCommand {
    FillRect(f64, f64, f64, f64),
    ClearRect(f64, f64, f64, f64),
    StrokeRect(f64, f64, f64, f64),
    BeginPath,
    MoveTo(f64, f64),
    LineTo(f64, f64),
    ClosePath,
    Arc(f64, f64, f64, f64, f64, bool),
    Fill,
    Stroke,
    FillText(String, f64, f64),
    StrokeText(String, f64, f64),
    SetFillStyle(u32),
    SetStrokeStyle(u32),
    SetLineWidth(f64),
    SetFont(String),
    Save,
    Restore,
}

pub struct Interp {
    pub dom: Dom,
    pub sheets: Vec<Stylesheet>,
    pub global: EnvRef,
    pub listeners: Vec<(NodeId, String, Value)>,
    pub capture_listeners: Vec<(NodeId, String, Value)>,
    pub frames: Vec<(u64, Value)>,
    pub next_frame_id: u64,
    pub canvas_commands: Vec<(NodeId, CanvasCommand)>,
    watchers: Vec<MutationWatcher>,
    mutation_records: Vec<MutationRecord>,
    next_watcher_id: u64,
    resize_watchers: Vec<ResizeWatcher>,
    yield_stack: Vec<Vec<Value>>,
    microtasks: Vec<Value>,
    pub pending_navigation: Option<String>,
    pub logs: Vec<String>,
    pub location: String,
    pub title: String,
    pub cookies: String,
    pub storage: HashMap<String, String>,
    pub session: HashMap<String, String>,
    pub seed: u64,
    onclick: HashMap<NodeId, Value>,
    depth: usize,
}

impl Interp {
    pub fn new(dom: Dom, sheets: Vec<Stylesheet>, location: String) -> Self {
        let title = dom.title();
        let global = Env::new(None);
        let mut it = Self {
            dom, sheets, global: global.clone(), listeners: Vec::new(), capture_listeners: Vec::new(), frames: Vec::new(), next_frame_id: 1, canvas_commands: Vec::new(), watchers: Vec::new(), mutation_records: Vec::new(), next_watcher_id: 1, resize_watchers: Vec::new(), yield_stack: Vec::new(), microtasks: Vec::new(), pending_navigation: None,
            logs: Vec::new(), title, location, cookies: String::new(), storage: HashMap::new(), session: HashMap::new(), seed: 0x9e37_79b9_7f4a_7c15, onclick: HashMap::new(), depth: 0,
        };
        it.install_globals();
        it
    }

    fn install_globals(&mut self) {
        let console = JsObject::new(ObjKind::Console);
        let math = JsObject::new(ObjKind::Math);
        let window = JsObject::new(ObjKind::Window);
        let document = JsObject::new(ObjKind::Document);
        let location = JsObject::new(ObjKind::Location);
        {
            let mut w = window.borrow_mut();
            w.props.insert("console".into(), Value::Object(console.clone()));
            w.props.insert("Math".into(), Value::Object(math.clone()));
            w.props.insert("document".into(), Value::Object(document.clone()));
            w.props.insert("location".into(), Value::Object(location.clone()));
        }
        let wv = Value::Object(window);
        {
            let mut g = self.global.borrow_mut();
            g.define("window", wv.clone());
            g.define("self", wv.clone());
            g.define("globalThis", wv);
            g.define("console", Value::Object(console));
            g.define("Math", Value::Object(math));
            g.define("document", Value::Object(document));
            g.define("location", Value::Object(location));
            g.define("undefined", Value::Undefined);
            g.define("NaN", Value::Num(f64::NAN));
            g.define("Infinity", Value::Num(f64::INFINITY));
            g.define("parseInt", Value::Native(Rc::new(|_, a, _| {
                let s = a.first().map(to_string).unwrap_or_default();
                Ok(Value::Num(s.trim().parse().unwrap_or(f64::NAN)))
            })));
            g.define("parseFloat", Value::Native(Rc::new(|_, a, _| {
                let s = a.first().map(to_string).unwrap_or_default();
                Ok(Value::Num(s.trim().parse().unwrap_or(f64::NAN)))
            })));
            g.define("isNaN", Value::Native(Rc::new(|_, a, _| {
                Ok(Value::Bool(a.first().map(|v| to_num(v).is_nan()).unwrap_or(true)))
            })));
            g.define("String", Value::Native(Rc::new(|_, a, _| {
                Ok(Value::Str(a.first().map(to_string).unwrap_or_default()))
            })));
            g.define("Number", Value::Native(Rc::new(|_, a, _| {
                Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0)))
            })));
            g.define("Boolean", Value::Native(Rc::new(|_, a, _| {
                Ok(Value::Bool(a.first().map(truthy).unwrap_or(false)))
            })));
            g.define("Array", Value::Native(Rc::new(|_, a, _| {
                let o = JsObject::new(ObjKind::Array);
                for (i, v) in a.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), v.clone()); }
                o.borrow_mut().props.insert("length".into(), Value::Num(a.len() as f64));
                Ok(Value::Object(o))
            })));
            g.define("RegExp", Value::Native(Rc::new(|_, a, _| {
                let (src, mut fl) = match a.first() {
                    Some(v) if regex_parts(v).is_some() => {
                        let (s, f, _, _) = regex_parts(v).unwrap();
                        (s, f)
                    }
                    _ => (a.first().map(to_string).unwrap_or_default(), String::new()),
                };
                if let Some(f) = a.get(1) { fl = to_string(f); }
                Ok(regex_value(&src, &fl))
            })));
            g.define("setTimeout", Value::Native(Rc::new(|it, a, _| {
                if let Some(Value::Func(f)) = a.first() {
                    it.listeners.push((usize::MAX, "timer".into(), Value::Func(f.clone())));
                }
                Ok(Value::Num(1.0))
            })));
            g.define("setInterval", Value::Native(Rc::new(|it, a, _| {
                if let Some(Value::Func(f)) = a.first() {
                    it.listeners.push((usize::MAX, "timer".into(), Value::Func(f.clone())));
                }
                Ok(Value::Num(1.0))
            })));
            let json = JsObject::new(ObjKind::Plain);
            json.borrow_mut().props.insert("stringify".into(), Value::Native(Rc::new(|_, a, _| {
                Ok(Value::Str(json_stringify(a.first().unwrap_or(&Value::Undefined))))
            })));
            json.borrow_mut().props.insert("parse".into(), Value::Native(Rc::new(|_, a, _| {
                Ok(json_parse(&a.first().map(to_string).unwrap_or_default()).unwrap_or(Value::Null))
            })));
            g.define("JSON", Value::Object(json));
            g.define("queueMicrotask", Value::Native(Rc::new(|it, a, _| {
                if let Some(f @ (Value::Func(_) | Value::Native(_))) = a.first() { it.microtasks.push(f.clone()); }
                Ok(Value::Undefined)
            })));
            let performance = JsObject::new(ObjKind::Plain);
            performance.borrow_mut().props.insert("now".into(), Value::Native(Rc::new(|_, _, _| {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
                Ok(Value::Num(now))
            })));
            g.define("performance", Value::Object(performance));
            g.define("TextEncoder", Value::Native(Rc::new(|_, _, _| {
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("encoding".into(), Value::Str("utf-8".into()));
                o.borrow_mut().props.insert("encode".into(), Value::Native(Rc::new(|_, a, _| {
                    let text = a.first().map(to_string).unwrap_or_default();
                    Ok(typed_array("Uint8Array", string_to_bytes(&text)))
                })));
                Ok(Value::Object(o))
            })));
            g.define("TextDecoder", Value::Native(Rc::new(|_, _, _| {
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("decode".into(), Value::Native(Rc::new(|_, a, _| {
                    let bytes = a.first().map(object_bytes).unwrap_or_default();
                    Ok(Value::Str(String::from_utf8_lossy(&bytes).into_owned()))
                })));
                Ok(Value::Object(o))
            })));
            g.define("URLSearchParams", Value::Native(Rc::new(|_, a, _| {
                let source = a.first().map(to_string).unwrap_or_default();
                Ok(search_params_object(query_pairs(&source)))
            })));
            g.define("URL", Value::Native(Rc::new(|_, a, _| {
                let raw = a.first().map(to_string).unwrap_or_default();
                let parsed = ferrum_url::Url::parse(&raw).ok();
                let o = JsObject::new(ObjKind::Plain);
                {
                    let mut b = o.borrow_mut();
                    b.props.insert("href".into(), Value::Str(raw.clone()));
                    b.props.insert("protocol".into(), Value::Str(parsed.as_ref().map(|u| format!("{}:", u.scheme)).unwrap_or_default()));
                    b.props.insert("host".into(), Value::Str(parsed.as_ref().map(|u| u.host_str()).unwrap_or_default().into()));
                    b.props.insert("pathname".into(), Value::Str(parsed.as_ref().map(|u| u.path.clone()).unwrap_or_default()));
                    b.props.insert("search".into(), Value::Str(parsed.as_ref().and_then(|u| u.query.clone()).map(|q| format!("?{q}")).unwrap_or_default()));
                }
                let params = match &parsed { Some(u) => u.query.clone().unwrap_or_default(), None => String::new() };
                o.borrow_mut().props.insert("searchParams".into(), search_params_object(query_pairs(&params)));
                Ok(Value::Object(o))
            })));
            g.define("Blob", Value::Native(Rc::new(|_, a, _| {
                let parts = a.first().cloned().unwrap_or(Value::Undefined);
                let text = match &parts {
                    Value::Object(o) if o.borrow().kind == ObjKind::Document => String::new(),
                    Value::Object(o) => {
                        let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                        (0..n).map(|i| to_string(&o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined))).collect::<Vec<_>>().join("")
                    }
                    other => to_string(other),
                };
                let mime = a.get(1).and_then(|v| match v { Value::Object(o) => o.borrow().props.get("type").cloned(), _ => None }).map(|v| to_string(&v)).unwrap_or_default();
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("__text".into(), Value::Str(text.clone()));
                o.borrow_mut().props.insert("size".into(), Value::Num(text.len() as f64));
                o.borrow_mut().props.insert("type".into(), Value::Str(mime));
                o.borrow_mut().props.insert("text".into(), Value::Native(Rc::new(|_, _, this| {
                    Ok(match &this { Value::Object(o) => o.borrow().props.get("__text").cloned().unwrap_or(Value::Str(String::new())), _ => Value::Str(String::new()) })
                })));
                o.borrow_mut().props.insert("arrayBuffer".into(), Value::Native(Rc::new(|_, _, this| {
                    let text = match &this { Value::Object(o) => match o.borrow().props.get("__text") { Some(Value::Str(s)) => s.clone(), _ => String::new() }, _ => String::new() };
                    Ok(typed_array("Uint8Array", string_to_bytes(&text)))
                })));
                Ok(Value::Object(o))
            })));
            g.define("EventTarget", Value::Native(Rc::new(|_, _, _| {
                let o = JsObject::new(ObjKind::Plain);
                event_target_methods(&Value::Object(o.clone()));
                Ok(Value::Object(o))
            })));
            g.define("AbortController", Value::Native(Rc::new(|_, _, _| {
                let signal = JsObject::new(ObjKind::Plain);
                signal.borrow_mut().props.insert("aborted".into(), Value::Bool(false));
                event_target_methods(&Value::Object(signal.clone()));
                let controller = JsObject::new(ObjKind::Plain);
                controller.borrow_mut().props.insert("signal".into(), Value::Object(signal.clone()));
                let signal_for_abort = signal.clone();
                controller.borrow_mut().props.insert("abort".into(), Value::Native(Rc::new(move |it, _, _| {
                    signal_for_abort.borrow_mut().props.insert("aborted".into(), Value::Bool(true));
                    let event = JsObject::new(ObjKind::Plain);
                    event.borrow_mut().props.insert("type".into(), Value::Str("abort".into()));
                    event.borrow_mut().props.insert("target".into(), Value::Object(signal_for_abort.clone()));
                    let dispatch = it.get_prop(Value::Object(signal_for_abort.clone()), "dispatchEvent").unwrap_or(Value::Undefined);
                    let _ = it.call_value(&dispatch, Value::Object(signal_for_abort.clone()), &[Value::Object(event)]);
                    Ok(Value::Undefined)
                })));
                Ok(Value::Object(controller))
            })));
            for name in ["ArrayBuffer", "Uint8Array", "Int8Array", "Uint16Array", "Int16Array", "Uint32Array", "Int32Array", "Float32Array", "Float64Array"] {
                let kind = name.to_string();
                let ctor = JsObject::new(ObjKind::Plain);
                let kind_for_ctor = kind.clone();
                ctor.borrow_mut().props.insert("__construct".into(), Value::Native(Rc::new(move |_, a, _| {
                    let first = a.first().cloned().unwrap_or(Value::Num(0.0));
                    if kind_for_ctor == "ArrayBuffer" {
                        let length = to_num(&first) as usize;
                        let buffer = JsObject::new(ObjKind::Plain);
                        buffer.borrow_mut().props.insert("__kind".into(), Value::Str("ArrayBuffer".into()));
                        buffer.borrow_mut().props.insert("__bytes".into(), Value::Str(bytes_to_string(&vec![0u8; length])));
                        buffer.borrow_mut().props.insert("byteLength".into(), Value::Num(length as f64));
                        return Ok(Value::Object(buffer));
                    }
                    let unit = element_size(&kind_for_ctor);
                    let bytes = match first {
                        Value::Num(n) => vec![0u8; (n as usize) * unit],
                        Value::Object(o) if o.borrow().props.get("__kind").and_then(|v| match v { Value::Str(s) => Some(s.as_str()), _ => None }) == Some("ArrayBuffer") => {
                            match o.borrow().props.get("__bytes") { Some(Value::Str(s)) => string_to_bytes(s), _ => Vec::new() }
                        }
                        Value::Object(ref o) => {
                            let count = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                            let mut bytes = vec![0u8; count * unit];
                            for i in 0..count {
                                let value = o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Num(0.0));
                                typed_encode(&kind_for_ctor, &mut bytes, i, to_num(&value));
                            }
                            bytes
                        }
                        _ => Vec::new(),
                    };
                    Ok(typed_array(&kind_for_ctor, bytes))
                })));
                let kind_for_from = kind.clone();
                ctor.borrow_mut().props.insert("from".into(), Value::Native(Rc::new(move |it, a, _| {
                    let source = a.first().cloned().unwrap_or(Value::Undefined);
                    let values = it.values(&source);
                    let unit = element_size(&kind_for_from);
                    let mut bytes = vec![0u8; values.len() * unit];
                    for (i, value) in values.into_iter().enumerate() { typed_encode(&kind_for_from, &mut bytes, i, to_num(&value)); }
                    Ok(typed_array(&kind_for_from, bytes))
                })));
                g.define(name, Value::Object(ctor));
            }
            for name in ["Map", "Set", "WeakMap", "WeakSet"] {
                let kind = name.to_string();
                g.define(name, Value::Native(Rc::new(move |_, a, _| {
                    Ok(make_collection(&kind, a.first().cloned()))
                })));
            }
            g.define("Symbol", Value::Native(Rc::new(|_, a, _| {
                let description = a.first().map(to_string).unwrap_or_default();
                Ok(Value::Str(if description.is_empty() { "Symbol()".into() } else { format!("Symbol({description})") }))
            })));
            let intl = JsObject::new(ObjKind::Plain);
            intl.borrow_mut().props.insert("NumberFormat".into(), Value::Native(Rc::new(|_, a, _| {
                let _locale = a.first().map(to_string).unwrap_or_default();
                let formatter = JsObject::new(ObjKind::Plain);
                formatter.borrow_mut().props.insert("format".into(), Value::Native(Rc::new(|_, a, _| {
                    let value = a.first().map(to_num).unwrap_or(0.0);
                    let digits = 2usize;
                    let rounded = format!("{value:.digits$}");
                    let (integer, fraction) = rounded.split_once('.').unwrap_or((&rounded, ""));
                    let negative = integer.starts_with('-');
                    let raw = integer.trim_start_matches('-');
                    let mut grouped = String::new();
                    for (i, ch) in raw.chars().enumerate() {
                        if i > 0 && (raw.len() - i) % 3 == 0 { grouped.push(','); }
                        grouped.push(ch);
                    }
                    Ok(Value::Str(format!("{}{}{}", if negative { "-" } else { "" }, grouped,
                        if fraction.is_empty() { String::new() } else { format!(".{fraction}") })))
                })));
                Ok(Value::Object(formatter))
            })));
            g.define("Intl", Value::Object(intl));
            let object = JsObject::new(ObjKind::Plain);
            for (name, mode) in [("keys", "keys"), ("values", "values"), ("entries", "entries")] {
                let m = mode.to_string();
                object.borrow_mut().props.insert(name.into(), Value::Native(Rc::new(move |it, a, _| object_entries(it, a, &m))));
            }
            object.borrow_mut().props.insert("assign".into(), Value::Native(Rc::new(|_, a, _| {
                let Some(Value::Object(target)) = a.first() else { return Ok(Value::Undefined) };
                for source in &a[1..] {
                    if let Value::Object(o) = source {
                        let props: Vec<(String, Value)> = o.borrow().props.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                        for (k, v) in props { target.borrow_mut().props.insert(k, v); }
                    }
                }
                Ok(Value::Object(target.clone()))
            })));
            object.borrow_mut().props.insert("fromEntries".into(), Value::Native(Rc::new(|_, a, _| {
                let out = JsObject::new(ObjKind::Plain);
                if let Some(Value::Object(list)) = a.first() {
                    let n = to_num(list.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                    for i in 0..n {
                        if let Some(Value::Object(entry)) = list.borrow().props.get(&i.to_string()) {
                            let key = entry.borrow().props.get("0").map(to_string).unwrap_or_default();
                            let value = entry.borrow().props.get("1").cloned().unwrap_or(Value::Undefined);
                            out.borrow_mut().props.insert(key, value);
                        }
                    }
                }
                Ok(Value::Object(out))
            })));
            g.define("Object", Value::Object(object));
            let object_global = match g.get("Object") { Some(Value::Object(o)) => o.clone(), _ => JsObject::new(ObjKind::Plain) };
            object_global.borrow_mut().props.insert("freeze".into(), Value::Native(Rc::new(|_, a, _| {
                if let Some(Value::Object(o)) = a.first() { o.borrow_mut().props.insert("__frozen".into(), Value::Bool(true)); return Ok(Value::Object(o.clone())); }
                Ok(a.first().cloned().unwrap_or(Value::Undefined))
            })));
            object_global.borrow_mut().props.insert("seal".into(), Value::Native(Rc::new(|_, a, _| {
                if let Some(Value::Object(o)) = a.first() { o.borrow_mut().props.insert("__sealed".into(), Value::Bool(true)); return Ok(Value::Object(o.clone())); }
                Ok(a.first().cloned().unwrap_or(Value::Undefined))
            })));
            object_global.borrow_mut().props.insert("create".into(), Value::Native(Rc::new(|_, a, _| {
                let o = JsObject::new(ObjKind::Plain);
                if let Some(Value::Object(proto)) = a.first() { o.borrow_mut().props.insert("__proto__".into(), Value::Object(proto.clone())); }
                Ok(Value::Object(o))
            })));
            object_global.borrow_mut().props.insert("getPrototypeOf".into(), Value::Native(Rc::new(|_, a, _| {
                if let Some(Value::Object(o)) = a.first() { return Ok(o.borrow().props.get("__proto__").cloned().unwrap_or(Value::Null)); }
                Ok(Value::Null)
            })));
            object_global.borrow_mut().props.insert("defineProperty".into(), Value::Native(Rc::new(|_, a, _| {
                if let (Some(Value::Object(o)), Some(Value::Str(key))) = (a.first(), a.get(1)) {
                    let value = match a.get(2) { Some(Value::Object(d)) => d.borrow().props.get("value").cloned().unwrap_or(Value::Undefined), other => other.cloned().unwrap_or(Value::Undefined) };
                    o.borrow_mut().props.insert(key.clone(), value);
                    return Ok(Value::Object(o.clone()));
                }
                Ok(Value::Undefined)
            })));
            let reflect = JsObject::new(ObjKind::Plain);
            reflect.borrow_mut().props.insert("get".into(), Value::Native(Rc::new(|it, a, _| {
                let target = a.first().cloned().unwrap_or(Value::Undefined);
                let key = a.get(1).map(to_string).unwrap_or_default();
                Ok(it.get_prop(target, &key).unwrap_or(Value::Undefined))
            })));
            reflect.borrow_mut().props.insert("set".into(), Value::Native(Rc::new(|it, a, _| {
                let target = a.first().cloned().unwrap_or(Value::Undefined);
                let key = a.get(1).map(to_string).unwrap_or_default();
                let value = a.get(2).cloned().unwrap_or(Value::Undefined);
                it.set_prop(target, &key, value);
                Ok(Value::Bool(true))
            })));
            reflect.borrow_mut().props.insert("has".into(), Value::Native(Rc::new(|it, a, _| {
                let target = a.first().cloned().unwrap_or(Value::Undefined);
                let key = a.get(1).map(to_string).unwrap_or_default();
                Ok(Value::Bool(it.get_prop(target, &key).is_some()))
            })));
            reflect.borrow_mut().props.insert("ownKeys".into(), Value::Native(Rc::new(|_, a, _| {
                let mut keys: Vec<String> = match a.first() { Some(Value::Object(o)) => o.borrow().props.keys().filter(|k| !k.starts_with("__")).cloned().collect(), _ => Vec::new() };
                keys.sort();
                Ok(Value::Object(array_of(keys.into_iter().map(Value::Str).collect())))
            })));
            reflect.borrow_mut().props.insert("deleteProperty".into(), Value::Native(Rc::new(|_, a, _| {
                if let (Some(Value::Object(o)), Some(Value::Str(key))) = (a.first(), a.get(1)) {
                    return Ok(Value::Bool(o.borrow_mut().props.remove(key).is_some()));
                }
                Ok(Value::Bool(false))
            })));
            g.define("Reflect", Value::Object(reflect));
            g.define("Proxy", Value::Native(Rc::new(|_, a, _| {
                let target = a.first().cloned().unwrap_or(Value::Undefined);
                let handler = a.get(1).cloned().unwrap_or(Value::Undefined);
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("__proxy_target".into(), target);
                o.borrow_mut().props.insert("__proxy_handler".into(), handler);
                Ok(Value::Object(o))
            })));
            for name in ["Event", "CustomEvent"] {
                let n = name.to_string();
                g.define(name, Value::Native(Rc::new(move |_, a, _| {
                    let o = JsObject::new(ObjKind::Plain);
                    let mut b = o.borrow_mut();
                    let init = if n == "CustomEvent" { a.get(1) } else { a.get(1) };
                    if n == "CustomEvent" {
                        let detail = init.and_then(|v| match v { Value::Object(o) => o.borrow().props.get("detail").cloned(), _ => None });
                        b.props.insert("detail".into(), detail.unwrap_or(Value::Undefined));
                    }
                    b.props.insert("type".into(), a.first().map(to_string).map(Value::Str).unwrap_or(Value::Undefined));
                    let bubbles = matches!(init, Some(Value::Object(o)) if matches!(o.borrow().props.get("bubbles"), Some(Value::Bool(true))));
                    b.props.insert("bubbles".into(), Value::Bool(bubbles));
                    drop(b);
                    Ok(Value::Object(o))
                })));
            }
            let promise = JsObject::new(ObjKind::Plain);
            promise.borrow_mut().props.insert("resolve".into(), Value::Native(Rc::new(|_, a, _| {
                Ok(promise_of(a.first().cloned().unwrap_or(Value::Undefined)))
            })));
            promise.borrow_mut().props.insert("reject".into(), Value::Native(Rc::new(|_, a, _| {
                Ok(promise_of(a.first().cloned().unwrap_or(Value::Undefined)))
            })));
            promise.borrow_mut().props.insert("all".into(), Value::Native(Rc::new(|_, a, _| {
                let values = if let Some(Value::Object(o)) = a.first() {
                    let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                    (0..n).map(|i| o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined)).collect()
                } else { Vec::new() };
                Ok(promise_of(Value::Object(array_of(values))))
            })));
            g.define("Promise", Value::Object(promise));
            g.define("fetch", Value::Native(Rc::new(|it, a, _| {
                let raw_url = a.first().map(to_string).unwrap_or_default();
                let url = match ferrum_url::Url::parse(&it.location).and_then(|u| u.join(&raw_url)) {
                    Ok(u) => u.to_string(),
                    Err(_) => raw_url,
                };
                let mut client = ferrum_http::Client::new();
                if it.location.starts_with("https://") { client = client.insecure(); }
                let response = match client.get(&url) { Ok(r) => r, Err(e) => return Err(Value::Str(e.to_string())) };
                let status = response.status as f64;
                let body = Rc::new(response.text());
                let obj = JsObject::new(ObjKind::Plain);
                {
                    let mut p = obj.borrow_mut();
                    p.props.insert("status".into(), Value::Num(status));
                    p.props.insert("ok".into(), Value::Bool(status >= 200.0 && status < 300.0));
                    let b = body.clone();
                    p.props.insert("text".into(), Value::Native(Rc::new(move |_, _, _| Ok(Value::Str((*b).clone())))));
                    let b = body.clone();
                    p.props.insert("json".into(), Value::Native(Rc::new(move |_, _, _| Ok(json_parse(&b).unwrap_or(Value::Null)))));
                }
                let holder = Rc::new(RefCell::new(Value::Undefined));
                let h = holder.clone();
                obj.borrow_mut().props.insert("then".into(), Value::Native(Rc::new(move |it, a, _| {
                    if let Some(f) = a.first() {
                        let resp = h.borrow().clone();
                        it.call_value(f, Value::Undefined, &[resp])?;
                    }
                    Ok(Value::Undefined)
                })));
                holder.replace(Value::Object(obj.clone()));
                Ok(Value::Object(obj))
            })));

            g.define("alert", Value::Native(Rc::new(|_, a, _| {
                Ok(Value::Str(a.first().map(to_string).unwrap_or_default()))
            })));
            g.define("ResizeObserver", Value::Native(Rc::new(|_, a, _| {
                let callback = a.first().cloned().unwrap_or(Value::Undefined);
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("__callback".into(), callback);
                o.borrow_mut().props.insert("observe".into(), Value::Native(Rc::new(|it, a, this| {
                    let target = match a.first() { Some(Value::Object(o)) => match o.borrow().kind { ObjKind::Dom(n) => n, _ => return Ok(Value::Undefined) }, _ => return Ok(Value::Undefined) };
                    let (id, callback) = match &this {
                        Value::Object(o) => {
                            let cb = o.borrow().props.get("__callback").cloned().unwrap_or(Value::Undefined);
                            let id = o.borrow().props.get("__id").map(to_num).unwrap_or(0.0) as u64;
                            (id, cb)
                        }
                        _ => (0, Value::Undefined),
                    };
                    let id = if id == 0 { let id = it.next_watcher_id; it.next_watcher_id += 1; id } else { id };
                    if let Value::Object(o) = &this { o.borrow_mut().props.insert("__id".into(), Value::Num(id as f64)); }
                    it.resize_watchers.retain(|w| w.target != target);
                    it.resize_watchers.push(ResizeWatcher { id, target, callback, last: (f64::NAN, f64::NAN) });
                    Ok(Value::Undefined)
                })));
                o.borrow_mut().props.insert("unobserve".into(), Value::Native(Rc::new(|it, a, this| {
                    let target = match a.first() { Some(Value::Object(o)) => match o.borrow().kind { ObjKind::Dom(n) => n, _ => return Ok(Value::Undefined) }, _ => return Ok(Value::Undefined) };
                    let id = if let Value::Object(o) = this { o.borrow().props.get("__id").map(to_num).unwrap_or(0.0) as u64 } else { 0 };
                    it.resize_watchers.retain(|w| w.id != id || w.target != target);
                    Ok(Value::Undefined)
                })));
                o.borrow_mut().props.insert("disconnect".into(), Value::Native(Rc::new(|it, _, this| {
                    let id = if let Value::Object(o) = this { o.borrow().props.get("__id").map(to_num).unwrap_or(0.0) as u64 } else { 0 };
                    it.resize_watchers.retain(|w| w.id != id);
                    Ok(Value::Undefined)
                })));
                Ok(Value::Object(o))
            })));
            g.define("MutationObserver", Value::Native(Rc::new(|_, a, _| {
                let callback = a.first().cloned().unwrap_or(Value::Undefined);
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("__callback".into(), callback);
                o.borrow_mut().props.insert("observe".into(), Value::Native(Rc::new(|it, a, this| {
                    let target = match a.first() { Some(Value::Object(o)) => match o.borrow().kind { ObjKind::Dom(n) => n, _ => return Ok(Value::Undefined) }, _ => return Ok(Value::Undefined) };
                    let opts = match a.get(1) { Some(Value::Object(o)) => {
                        let b = o.borrow();
                        MutationOptions {
                            child_list: matches!(b.props.get("childList"), Some(Value::Bool(true))),
                            attributes: matches!(b.props.get("attributes"), Some(Value::Bool(true))),
                            character_data: matches!(b.props.get("characterData"), Some(Value::Bool(true))),
                            subtree: matches!(b.props.get("subtree"), Some(Value::Bool(true))),
                        }
                    }, _ => MutationOptions::default() };
                    let (id, callback) = match &this {
                        Value::Object(o) => {
                            let cb = o.borrow().props.get("__callback").cloned().unwrap_or(Value::Undefined);
                            let id = o.borrow().props.get("__id").map(to_num).unwrap_or(0.0) as u64;
                            (id, cb)
                        }
                        _ => (0, Value::Undefined),
                    };
                    let id = if id == 0 { let id = it.next_watcher_id; it.next_watcher_id += 1; id } else { id };
                    if let Value::Object(o) = &this { o.borrow_mut().props.insert("__id".into(), Value::Num(id as f64)); }
                    it.watchers.push(MutationWatcher { id, target, options: opts, callback });
                    Ok(Value::Undefined)
                })));
                o.borrow_mut().props.insert("disconnect".into(), Value::Native(Rc::new(|it, _, this| {
                    let id = if let Value::Object(o) = this { o.borrow().props.get("__id").map(to_num).unwrap_or(0.0) as u64 } else { 0 };
                    it.watchers.retain(|w| w.id != id);
                    Ok(Value::Undefined)
                })));
                o.borrow_mut().props.insert("takeRecords".into(), Value::Native(Rc::new(|it, _, this| {
                    let id = if let Value::Object(o) = this { o.borrow().props.get("__id").map(to_num).unwrap_or(0.0) as u64 } else { 0 };
                    let matching: Vec<usize> = if let Some(w) = it.watchers.iter().find(|w| w.id == id) {
                        it.mutation_records.iter().enumerate().filter(|(_, r)| it.record_matches(w, r)).map(|(i, _)| i).collect()
                    } else { Vec::new() };
                    let records = matching.iter().filter_map(|&i| it.mutation_records.get(i)).cloned().collect::<Vec<_>>();
                    let values = records.iter().map(|r| {
                        let o = JsObject::new(ObjKind::Plain);
                        o.borrow_mut().props.insert("type".into(), Value::Str(r.kind.clone()));
                        o.borrow_mut().props.insert("target".into(), it.dom_value(r.target));
                        o.borrow_mut().props.insert("attributeName".into(), Value::Str(r.attribute_name.clone()));
                        o.borrow_mut().props.insert("oldValue".into(), Value::Str(r.old_value.clone()));
                        o.borrow_mut().props.insert("newValue".into(), Value::Str(r.new_value.clone()));
                        Value::Object(o)
                    }).collect();
                    let mut index = 0;
                    it.mutation_records.retain(|_| { let keep = !matching.contains(&index); index += 1; keep });
                    Ok(Value::Object(array_of(values)))
                })));
                Ok(Value::Object(o))
            })));
            g.define("getComputedStyle", Value::Native(Rc::new(|it, a, _| {
                let Some(Value::Object(o)) = a.first() else { return Ok(Value::Null) };
                let ObjKind::Dom(id) = o.borrow().kind else { return Ok(Value::Null) };
                Ok(it.computed_style_object(id))
            })));
            g.define("matchMedia", Value::Native(Rc::new(|_, a, _| {
                let query = a.first().map(to_string).unwrap_or_default();
                let width = 1024.0f64;
                let mut matches = true;
                if let Some(rest) = query.split("min-width").nth(1) {
                    let value = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect::<String>().parse::<f64>().unwrap_or(0.0);
                    matches &= width >= value;
                }
                if let Some(rest) = query.split("max-width").nth(1) {
                    let value = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect::<String>().parse::<f64>().unwrap_or(f64::MAX);
                    matches &= width <= value;
                }
                let o = JsObject::new(ObjKind::Plain);
                o.borrow_mut().props.insert("media".into(), Value::Str(query));
                o.borrow_mut().props.insert("matches".into(), Value::Bool(matches));
                Ok(Value::Object(o))
            })));
            g.define("requestAnimationFrame", Value::Native(Rc::new(|it, a, _| {
                if let Some(Value::Func(f)) = a.first() {
                    let id = it.next_frame_id;
                    it.next_frame_id += 1;
                    it.frames.push((id, Value::Func(f.clone())));
                    Ok(Value::Num(id as f64))
                } else { Ok(Value::Num(0.0)) }
            })));
            g.define("cancelAnimationFrame", Value::Native(Rc::new(|it, a, _| {
                let id = a.first().map(to_num).unwrap_or(0.0) as u64;
                it.frames.retain(|(fid, _)| *fid != id);
                Ok(Value::Undefined)
            })));
            let storage_obj = |session: bool| {
                let o = JsObject::new(ObjKind::Plain);
                let get = Rc::new(move |it: &mut Interp, a: &[Value], _: Value| {
                    let key = a.first().map(to_string).unwrap_or_default();
                    let map = if session { &it.session } else { &it.storage };
                    Ok(map.get(&key).map(|v| Value::Str(v.clone())).unwrap_or(Value::Null))
                });
                let set = Rc::new(move |it: &mut Interp, a: &[Value], _: Value| {
                    let key = a.first().map(to_string).unwrap_or_default();
                    let val = a.get(1).map(to_string).unwrap_or_default();
                    let old = if session { it.session.get(&key) } else { it.storage.get(&key) }.cloned().unwrap_or_default();
                    let map = if session { &mut it.session } else { &mut it.storage };
                    map.insert(key.clone(), val.clone());
                    it.fire_storage_event(&key, &old, &val, if session { "sessionStorage" } else { "localStorage" });
                    Ok(Value::Undefined)
                });
                let remove = Rc::new(move |it: &mut Interp, a: &[Value], _: Value| {
                    let key = a.first().map(to_string).unwrap_or_default();
                    let old = if session { it.session.get(&key) } else { it.storage.get(&key) }.cloned().unwrap_or_default();
                    let map = if session { &mut it.session } else { &mut it.storage };
                    map.remove(&key);
                    it.fire_storage_event(&key, &old, "", if session { "sessionStorage" } else { "localStorage" });
                    Ok(Value::Undefined)
                });
                o.borrow_mut().props.insert("getItem".into(), Value::Native(get));
                o.borrow_mut().props.insert("setItem".into(), Value::Native(set));
                o.borrow_mut().props.insert("removeItem".into(), Value::Native(remove));
                Value::Object(o)
            };
            g.define("localStorage", storage_obj(false));
            g.define("sessionStorage", storage_obj(true));
            let nav = JsObject::new(ObjKind::Plain);
            nav.borrow_mut().props.insert("userAgent".into(), Value::Str("Ferrum/0.1 (rust-browser)".into()));
            nav.borrow_mut().props.insert("language".into(), Value::Str("ru".into()));
            g.define("navigator", Value::Object(nav));
        }
    }

    pub fn run_scripts(&mut self, scripts: &[(String, String)]) -> Result<(), String> {
        for (code, _) in scripts {
            let stmts = crate::parse(code)?;
            match self.exec_block(&stmts, self.global.clone(), Value::Undefined) {
                Flow::Throw(v) => return Err(format!("uncaught: {}", to_string(&v))),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn run_inline_scripts(&mut self) -> Result<(), String> {
        let ids = self.dom.query_selector_all("script");
        let scripts: Vec<(String, String)> = ids.into_iter()
            .filter(|&id| self.dom.attr(id, "src").is_none())
            .map(|id| (self.dom.text_content(id), self.location.clone()))
            .collect();
        self.run_scripts(&scripts)
    }

    pub fn global_value(&self, name: &str) -> Option<Value> { self.global.borrow().get(name) }

    pub fn computed_style(&mut self, id: NodeId) -> ComputedStyle {
        let parents: Vec<NodeId> = {
            let mut v = Vec::new();
            let mut p = self.dom.nodes[id].parent;
            while let Some(x) = p { v.push(x); p = self.dom.nodes[x].parent; }
            v.into_iter().rev().collect()
        };
        let mut style = None;
        for p in parents { style = Some(compute_style(&self.dom, p, &self.sheets, style.as_ref())); }
        compute_style(&self.dom, id, &self.sheets, style.as_ref())
    }

    pub fn computed_style_object(&mut self, id: NodeId) -> Value {
        use ferrum_css::Display;
        let style = self.computed_style(id);
        let color = |value: u32| -> String {
            format!("rgb({}, {}, {})", (value >> 16) & 0xff, (value >> 8) & 0xff, value & 0xff)
        };
        let px = |v: Option<f32>| -> String { v.map(|x| format!("{x}px")).unwrap_or_else(|| "auto".into()) };
        let display = match style.display {
            Display::Inline => "inline", Display::Block => "block", Display::None => "none",
            Display::InlineBlock => "inline-block", Display::Flex => "flex",
        };
        let o = JsObject::new(ObjKind::Plain);
        let mut b = o.borrow_mut();
        b.props.insert("color".into(), Value::Str(color(style.color)));
        b.props.insert("backgroundColor".into(), Value::Str(color(style.background)));
        b.props.insert("borderColor".into(), Value::Str(color(style.border_color)));
        b.props.insert("fontSize".into(), Value::Str(format!("{}px", style.font_size)));
        b.props.insert("fontFamily".into(), Value::Str(style.font_family));
        b.props.insert("fontWeight".into(), Value::Str(style.font_weight.to_string()));
        b.props.insert("fontStyle".into(), Value::Str(style.font_style));
        b.props.insert("display".into(), Value::Str(display.into()));
        b.props.insert("width".into(), Value::Str(px(style.width)));
        b.props.insert("height".into(), Value::Str(px(style.height)));
        b.props.insert("maxWidth".into(), Value::Str(px(style.max_width)));
        b.props.insert("minWidth".into(), Value::Str(px(style.min_width)));
        b.props.insert("marginTop".into(), Value::Str(format!("{}px", style.margin.top)));
        b.props.insert("marginRight".into(), Value::Str(format!("{}px", style.margin.right)));
        b.props.insert("marginBottom".into(), Value::Str(format!("{}px", style.margin.bottom)));
        b.props.insert("marginLeft".into(), Value::Str(format!("{}px", style.margin.left)));
        b.props.insert("paddingTop".into(), Value::Str(format!("{}px", style.padding.top)));
        b.props.insert("paddingRight".into(), Value::Str(format!("{}px", style.padding.right)));
        b.props.insert("paddingBottom".into(), Value::Str(format!("{}px", style.padding.bottom)));
        b.props.insert("paddingLeft".into(), Value::Str(format!("{}px", style.padding.left)));
        b.props.insert("lineHeight".into(), Value::Str(format!("{}px", style.line_height)));
        b.props.insert("opacity".into(), Value::Str(style.opacity.to_string()));
        b.props.insert("position".into(), Value::Str(style.position));
        b.props.insert("textAlign".into(), Value::Str(style.text_align));
        b.props.insert("textDecoration".into(), Value::Str(style.text_decoration));
        b.props.insert("borderRadius".into(), Value::Str(format!("{}px", style.border_radius)));
        drop(b);
        Value::Object(o)
    }

    pub fn make_event(&self, event_type: &str, target: NodeId, bubbles: bool, detail: Value) -> Rc<RefCell<JsObject>> {
        let event = JsObject::new(ObjKind::Event);
        {
            let mut e = event.borrow_mut();
            e.props.insert("type".into(), Value::Str(event_type.into()));
            e.props.insert("target".into(), self.dom_value(target));
            e.props.insert("currentTarget".into(), self.dom_value(target));
            e.props.insert("bubbles".into(), Value::Bool(bubbles));
            e.props.insert("cancelable".into(), Value::Bool(true));
            e.props.insert("defaultPrevented".into(), Value::Bool(false));
            e.props.insert("detail".into(), detail);
            e.props.insert("__stop".into(), Value::Bool(false));
            e.props.insert("__stopImmediate".into(), Value::Bool(false));
            e.props.insert("stopPropagation".into(), Value::Native(Rc::new(|_, _, this| {
                if let Value::Object(o) = &this { o.borrow_mut().props.insert("__stop".into(), Value::Bool(true)); }
                Ok(Value::Undefined)
            })));
            e.props.insert("stopImmediatePropagation".into(), Value::Native(Rc::new(|_, _, this| {
                if let Value::Object(o) = &this {
                    let mut b = o.borrow_mut();
                    b.props.insert("__stop".into(), Value::Bool(true));
                    b.props.insert("__stopImmediate".into(), Value::Bool(true));
                }
                Ok(Value::Undefined)
            })));
            e.props.insert("preventDefault".into(), Value::Native(Rc::new(|_, _, this| {
                if let Value::Object(o) = &this { o.borrow_mut().props.insert("defaultPrevented".into(), Value::Bool(true)); }
                Ok(Value::Undefined)
            })));
        }
        event
    }

    fn fire(&mut self, id: NodeId, event: &Rc<RefCell<JsObject>>, capture: bool) -> Result<(), String> {
        let event_type = match event.borrow().props.get("type") { Some(Value::Str(s)) => s.clone(), _ => return Ok(()) };
        let handlers: Vec<Value> = if capture {
            self.capture_listeners.iter().filter(|(n, t, _)| *n == id && t == &event_type).map(|(_, _, f)| f.clone()).collect()
        } else {
            self.listeners.iter().filter(|(n, t, _)| *n == id && t == &event_type).map(|(_, _, f)| f.clone()).collect()
        };
        if handlers.is_empty() { return Ok(()); }
        event.borrow_mut().props.insert("currentTarget".into(), self.dom_value(id));
        let this = self.dom_value(id);
        for f in handlers {
            let stopped = matches!(event.borrow().props.get("__stopImmediate"), Some(Value::Bool(true)));
            if stopped { break; }
            if let Err(v) = self.call_value(&f, this.clone(), &[Value::Object(event.clone())]) {
                return Err(format!("event handler: {}", to_string(&v)));
            }
        }
        Ok(())
    }

    fn dispatch_with_event(&mut self, id: NodeId, event: &Rc<RefCell<JsObject>>) -> Result<(), String> {
        let mut chain = Vec::new();
        let mut current = Some(id);
        while let Some(node) = current {
            chain.push(node);
            current = self.dom.nodes[node].parent;
        }
        if self.dom.root != 0 && !chain.contains(&self.dom.root) { chain.push(self.dom.root); }
        chain.reverse();
        if chain.last() != Some(&id) { chain.push(id); }
        let bubbles = matches!(event.borrow().props.get("bubbles"), Some(Value::Bool(true)));
        let target_index = chain.len().saturating_sub(1);
        for &node in &chain[..target_index] {
            self.fire(node, event, true)?;
            if matches!(event.borrow().props.get("__stop"), Some(Value::Bool(true))) { return Ok(()); }
        }
        self.fire(id, event, true)?;
        if !matches!(event.borrow().props.get("__stop"), Some(Value::Bool(true))) {
            self.fire(id, event, false)?;
        }
        if bubbles && !matches!(event.borrow().props.get("__stop"), Some(Value::Bool(true))) {
            for &node in chain[..target_index].iter().rev() {
                self.fire(node, event, false)?;
                if matches!(event.borrow().props.get("__stop"), Some(Value::Bool(true))) { return Ok(()); }
            }
        }
        let event_type = match event.borrow().props.get("type") { Some(Value::Str(s)) => s.clone(), _ => return Ok(()) };
        let prop = format!("on{event_type}");
        if let Some(f) = self.get_prop(self.dom_value(id), &prop) {
            let _ = self.call_value(&f, self.dom_value(id), &[Value::Object(event.clone())]);
        }
        Ok(())
    }

    pub fn dispatch(&mut self, id: NodeId, event_type: &str) -> Result<(), String> {
        let event = self.make_event(event_type, id, true, Value::Undefined);
        self.dispatch_with_event(id, &event)
    }

    pub fn dispatch_event(&mut self, id: NodeId, event: Value) -> Result<Value, String> {
        let Value::Object(source) = event else { return Ok(Value::Bool(true)) };
        let (event_type, bubbles, detail) = {
            let b = source.borrow();
            let event_type = b.props.get("type").map(to_string).unwrap_or_default();
            let bubbles = matches!(b.props.get("bubbles"), Some(Value::Bool(true)));
            let detail = b.props.get("detail").cloned().unwrap_or(Value::Undefined);
            (event_type, bubbles, detail)
        };
        let event = self.make_event(&event_type, id, bubbles, detail);
        self.dispatch_with_event(id, &event)?;
        let prevented = matches!(event.borrow().props.get("defaultPrevented"), Some(Value::Bool(true)));
        Ok(Value::Bool(!prevented))
    }

    pub fn fire_storage_event(&mut self, key: &str, old: &str, new: &str, area: &str) {
        let event = self.make_event("storage", self.dom.root, false, Value::Undefined);
        {
            let mut b = event.borrow_mut();
            b.props.insert("key".into(), Value::Str(key.into()));
            b.props.insert("oldValue".into(), Value::Str(old.into()));
            b.props.insert("newValue".into(), Value::Str(new.into()));
            b.props.insert("storageArea".into(), Value::Str(area.into()));
        }
        let _ = self.fire(self.dom.root, &event, false);
    }

    fn deliver_resizes(&mut self) {
        if self.resize_watchers.is_empty() { return; }
        let watchers: Vec<_> = self.resize_watchers.iter().map(|w| (w.id, w.target, w.callback.clone(), w.last)).collect();
        for (id, target, callback, last) in watchers {
            let style = self.computed_style(target);
            let size = (style.width.unwrap_or(0.0) as f64, style.height.unwrap_or(0.0) as f64);
            let available = (self.dom.attr(target, "width").and_then(|v| v.parse::<f64>().ok()).unwrap_or(size.0),
                self.dom.attr(target, "height").and_then(|v| v.parse::<f64>().ok()).unwrap_or(size.1));
            let current = if available.0 > 0.0 || available.1 > 0.0 { available } else { size };
            if current == last { continue; }
            if let Some(w) = self.resize_watchers.iter_mut().find(|w| w.id == id) { w.last = current; }
            let rect = JsObject::new(ObjKind::Plain);
            {
                let mut b = rect.borrow_mut();
                b.props.insert("width".into(), Value::Num(current.0));
                b.props.insert("height".into(), Value::Num(current.1));
                b.props.insert("top".into(), Value::Num(0.0));
                b.props.insert("left".into(), Value::Num(0.0));
                b.props.insert("right".into(), Value::Num(current.0));
                b.props.insert("bottom".into(), Value::Num(current.1));
            }
            let entry = JsObject::new(ObjKind::Plain);
            entry.borrow_mut().props.insert("target".into(), self.dom_value(target));
            entry.borrow_mut().props.insert("contentRect".into(), Value::Object(rect));
            let observer = JsObject::new(ObjKind::Plain);
            observer.borrow_mut().props.insert("__id".into(), Value::Num(id as f64));
            let _ = self.call_value(&callback, Value::Object(observer), &[Value::Object(array_of(vec![Value::Object(entry)])), Value::Object(JsObject::new(ObjKind::Plain))]);
        }
    }

    pub fn run_timers(&mut self) {
        self.run_microtasks();
        self.run_frames();
        self.deliver_mutations();
        self.deliver_resizes();
        let timers: Vec<Value> = self.listeners.iter().filter(|(_, t, _)| t == "timer").map(|(_, _, f)| f.clone()).collect();
        self.listeners.retain(|(_, t, _)| t != "timer");
        for f in timers { let _ = self.call_value(&f, Value::Undefined, &[]); }
    }

    fn run_microtasks(&mut self) {
        let tasks = std::mem::take(&mut self.microtasks);
        for f in tasks { let _ = self.call_value(&f, Value::Undefined, &[]); }
    }

    pub fn run_frames(&mut self) {
        let frames = std::mem::take(&mut self.frames);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0);
        for (_, f) in frames { let _ = self.call_value(&f, Value::Undefined, &[Value::Num(now)]); }
    }

    /// Recorded drawing commands tagged with the canvas element they target.
    pub fn take_canvas_commands(&mut self) -> Vec<(NodeId, CanvasCommand)> {
        std::mem::take(&mut self.canvas_commands)
    }

    pub fn record_mutation(&mut self, target: NodeId, kind: &str, attr: &str, old: String, new: String, added: Vec<NodeId>, removed: Vec<NodeId>) {
        if self.watchers.is_empty() { return; }
        self.mutation_records.push(MutationRecord {
            kind: kind.into(), target, attribute_name: attr.into(), old_value: old, new_value: new, added, removed,
        });
    }

    fn mutation_records_for(&self, watcher: &MutationWatcher) -> Vec<Value> {
        self.mutation_records.iter().filter(|r| self.record_matches(watcher, r)).map(|r| {
            let o = JsObject::new(ObjKind::Plain);
            let mut b = o.borrow_mut();
            b.props.insert("type".into(), Value::Str(r.kind.clone()));
            b.props.insert("target".into(), self.dom_value(r.target));
            b.props.insert("attributeName".into(), Value::Str(r.attribute_name.clone()));
            b.props.insert("oldValue".into(), Value::Str(r.old_value.clone()));
            b.props.insert("newValue".into(), Value::Str(r.new_value.clone()));
            b.props.insert("addedNodes".into(), Value::Object(array_of(r.added.iter().map(|&n| self.dom_value(n)).collect())));
            b.props.insert("removedNodes".into(), Value::Object(array_of(r.removed.iter().map(|&n| self.dom_value(n)).collect())));
            drop(b);
            Value::Object(o)
        }).collect()
    }

    fn record_matches(&self, watcher: &MutationWatcher, r: &MutationRecord) -> bool {
        let relevant = r.target == watcher.target || (watcher.options.subtree && is_descendant(&self.dom, watcher.target, r.target));
        if !relevant { return false; }
        match r.kind.as_str() {
            "childList" => watcher.options.child_list,
            "attributes" => watcher.options.attributes,
            "characterData" => watcher.options.character_data,
            _ => false,
        }
    }

    pub fn deliver_mutations(&mut self) {
        if self.mutation_records.is_empty() || self.watchers.is_empty() { return; }
        let watchers: Vec<_> = self.watchers.iter().map(|w| (w.id, w.callback.clone())).collect();
        for (id, callback) in watchers {
            let records = self.mutation_records_for(self.watchers.iter().find(|w| w.id == id).unwrap());
            if !records.is_empty() {
                let arr = Value::Object(array_of(records));
                let _ = self.call_value(&callback, Value::Undefined, &[arr]);
            }
        }
        self.mutation_records.clear();
    }


    pub fn dom_value(&self, id: NodeId) -> Value {
        let kind = match self.dom.tag(id) {
            Some(_) => ObjKind::Dom(id),
            None => ObjKind::Dom(id),
        };
        Value::Object(JsObject::new(kind))
    }

    fn exec_block(&mut self, stmts: &[Stmt], env: EnvRef, this: Value) -> Flow {
        for s in stmts {
            match self.exec(s, env.clone(), this.clone()) {
                Flow::Normal => {}
                flow => return flow,
            }
        }
        Flow::Normal
    }

    fn destructure(&mut self, pattern: &Pat, value: Value, env: EnvRef) -> Result<(), Value> {
        match pattern {
            Pat::Ident(name) => { env.borrow_mut().set(name, value); Ok(()) }
            Pat::Rest(inner) => self.destructure(inner, value, env),
            Pat::Array(items) => {
                let values = self.values(&value);
                for (index, (item, default)) in items.iter().enumerate() {
                    if matches!(item, Pat::Rest(_)) {
                        self.destructure(item, Value::Object(array_of(values.get(index..).unwrap_or(&[]).to_vec())), env.clone())?;
                        break;
                    }
                    let mut current = values.get(index).cloned().unwrap_or(Value::Undefined);
                    if matches!(current, Value::Undefined) {
                        if let Some(expr) = default { current = self.eval(expr, env.clone(), Value::Undefined)?; }
                    }
                    self.destructure(item, current, env.clone())?;
                }
                Ok(())
            }
            Pat::Object(items) => {
                let source = match &value {
                    Value::Object(o) => o.clone(),
                    _ => return self.destructure(&Pat::Ident("_".into()), Value::Undefined, env),
                };
                let used: Vec<String> = items.iter().filter(|(k, _, _)| k != "...").map(|(k, _, _)| k.clone()).collect();
                for (key, item, default) in items {
                    if key == "..." {
                        if let Pat::Rest(inner) = item {
                            let rest = JsObject::new(ObjKind::Plain);
                            let props: Vec<(String, Value)> = source.borrow().props.iter()
                                .filter(|(k, _)| !used.contains(k) && !k.starts_with("__"))
                                .map(|(k, v)| (k.clone(), v.clone())).collect();
                            for (k, v) in props { rest.borrow_mut().props.insert(k, v); }
                            self.destructure(inner, Value::Object(rest), env.clone())?;
                        }
                        continue;
                    }
                    let mut current = { source.borrow().props.get(key).cloned().unwrap_or(Value::Undefined) };
                    if matches!(current, Value::Undefined) {
                        if let Some(expr) = default { current = self.eval(expr, env.clone(), Value::Undefined)?; }
                    }
                    self.destructure(item, current, env.clone())?;
                }
                Ok(())
            }
        }
    }

    fn exec(&mut self, stmt: &Stmt, env: EnvRef, this: Value) -> Flow {
        match stmt {
            Stmt::Empty => Flow::Normal,
            Stmt::Expr(e) => match self.eval(e, env, this) { Ok(_) => Flow::Normal, Err(v) => Flow::Throw(v) },
            Stmt::Var { kind: _, name, init } => {
                let v = match init { Some(e) => match self.eval(e, env.clone(), this) { Ok(v) => v, Err(v) => return Flow::Throw(v) }, None => Value::Undefined };
                env.borrow_mut().define(name, v);
                Flow::Normal
            }
            Stmt::VarPat { kind: _, pattern, init } => {
                let v = match init { Some(e) => match self.eval(e, env.clone(), this) { Ok(v) => v, Err(v) => return Flow::Throw(v) }, None => Value::Undefined };
                match self.destructure(pattern, v, env) { Ok(()) => Flow::Normal, Err(v) => Flow::Throw(v) }
            }
            Stmt::Class { name, parent, methods, statics } => {
                let parent_value = match parent {
                    Some(expr) => self.eval(expr, env.clone(), Value::Undefined).ok().unwrap_or(Value::Undefined),
                    None => Value::Undefined,
                };
                let parent_proto = match &parent_value {
                    Value::Object(o) => o.borrow().props.get("prototype").cloned().unwrap_or(Value::Object(o.clone())),
                    _ => Value::Undefined,
                };
                let proto = JsObject::new(ObjKind::Plain);
                if !matches!(parent_proto, Value::Undefined) { proto.borrow_mut().props.insert("__proto__".into(), parent_proto.clone()); }
                let method_env = Env::new(Some(env.clone()));
                if let Value::Object(p) = &parent_proto { method_env.borrow_mut().define("super", Value::Object(p.clone())); }
                for (method_name, method) in methods {
                    if method_name == "constructor" { continue; }
                    if let Ok(value) = self.eval(method, method_env.clone(), Value::Undefined) {
                        proto.borrow_mut().props.insert(method_name.clone(), value);
                    }
                }
                let constructor = methods.iter().find(|(n, _)| n == "constructor").map(|(_, e)| e);
                let constructor_fn = match constructor {
                    Some(expr) => self.eval(expr, method_env, Value::Undefined).unwrap_or(Value::Undefined),
                    None => match &parent_value {
                        Value::Object(o) => o.borrow().props.get("__ctor_fn").cloned().unwrap_or(Value::Undefined),
                        _ => Value::Undefined,
                    },
                };
                let proto_for_ctor = proto.clone();
                let ctor_fn = constructor_fn.clone();
                let constructor_native = Value::Native(Rc::new(move |it, args, _| {
                    let instance = JsObject::new(ObjKind::Plain);
                    instance.borrow_mut().props.insert("__proto__".into(), Value::Object(proto_for_ctor.clone()));
                    let instance_value = Value::Object(instance);
                    if !matches!(ctor_fn, Value::Undefined) {
                        it.call_value(&ctor_fn, instance_value.clone(), args)?;
                    }
                    Ok(instance_value)
                }));
                let class_object = JsObject::new(ObjKind::Plain);
                if !matches!(parent_value, Value::Undefined) {
                    class_object.borrow_mut().props.insert("__proto__".into(), parent_value);
                }
                class_object.borrow_mut().props.insert("__construct".into(), constructor_native);
                class_object.borrow_mut().props.insert("prototype".into(), Value::Object(proto));
                class_object.borrow_mut().props.insert("__ctor_fn".into(), constructor_fn.clone());
                for (static_name, static_method) in statics {
                    if let Ok(value) = self.eval(static_method, env.clone(), Value::Undefined) {
                        class_object.borrow_mut().props.insert(static_name.clone(), value);
                    }
                }
                env.borrow_mut().define(name, Value::Object(class_object));
                Flow::Normal
            }
            Stmt::Switch { expr, cases } => {
                let value = match self.eval(expr, env.clone(), this.clone()) { Ok(v) => v, Err(v) => return Flow::Throw(v) };
                let mut start = None;
                for (index, (label, _)) in cases.iter().enumerate() {
                    match label {
                        Some(label) => match self.eval(label, env.clone(), this.clone()) {
                            Ok(candidate) if strict_eq(&value, &candidate) => { start = Some(index); break; }
                            Err(v) => return Flow::Throw(v),
                            _ => {}
                        },
                        None => if start.is_none() { start = Some(index); },
                    }
                }
                if let Some(start) = start {
                    for (_, body) in &cases[start..] {
                        match self.exec_block(body, Env::new(Some(env.clone())), this.clone()) {
                            Flow::Normal | Flow::Continue => {}
                            Flow::Break => break,
                            other => return other,
                        }
                    }
                }
                Flow::Normal
            }
            Stmt::Function { name, params, body } => {
                let f = Value::Func(Rc::new(Function { name: Some(name.clone()), params: params.clone(), body: body.clone(), env: env.clone() }));
                env.borrow_mut().define(name, f);
                Flow::Normal
            }
            Stmt::GeneratorFunction { name, params, body } => {
                let f = Rc::new(Function { name: Some(name.clone()), params: params.clone(), body: body.clone(), env: env.clone() });
                let generator = Value::Native(Rc::new(move |it, args, this| {
                    it.yield_stack.push(Vec::new());
                    let _ = it.call_value(&Value::Func(f.clone()), this, args);
                    let values = it.yield_stack.pop().unwrap_or_default();
                    Ok(iterator_object(values))
                }));
                env.borrow_mut().define(name, generator);
                Flow::Normal
            }
            Stmt::Block(body) => self.exec_block(body, Env::new(Some(env)), this),
            Stmt::If { cond, then, otherwise } => {
                let c = match self.eval(cond, env.clone(), this.clone()) { Ok(v) => truthy(&v), Err(v) => return Flow::Throw(v) };
                self.exec(if c { then.as_ref() } else { otherwise.as_deref().unwrap_or(&Stmt::Empty) }, env, this)
            }
            Stmt::While { cond, body } => {
                loop {
                    let c = match self.eval(cond, env.clone(), this.clone()) { Ok(v) => truthy(&v), Err(v) => return Flow::Throw(v) };
                    if !c { break; }
                    match self.exec(body, Env::new(Some(env.clone())), this.clone()) {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Flow::Return(v),
                        Flow::Throw(v) => return Flow::Throw(v),
                    }
                }
                Flow::Normal
            }
            Stmt::DoWhile { body, cond } => {
                loop {
                    match self.exec(body, Env::new(Some(env.clone())), this.clone()) {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Flow::Return(v),
                        Flow::Throw(v) => return Flow::Throw(v),
                    }
                    let c = match self.eval(cond, env.clone(), this.clone()) { Ok(v) => truthy(&v), Err(v) => return Flow::Throw(v) };
                    if !c { break; }
                }
                Flow::Normal
            }
            Stmt::For { init, cond, update, body } => {
                let loop_env = Env::new(Some(env));
                if let Some(i) = init { if let Flow::Throw(v) = self.exec(i, loop_env.clone(), this.clone()) { return Flow::Throw(v); } }
                loop {
                    if let Some(c) = cond {
                        let ok = match self.eval(c, loop_env.clone(), this.clone()) { Ok(v) => truthy(&v), Err(v) => return Flow::Throw(v) };
                        if !ok { break; }
                    }
                    match self.exec(body, Env::new(Some(loop_env.clone())), this.clone()) {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Flow::Return(v),
                        Flow::Throw(v) => return Flow::Throw(v),
                    }
                    if let Some(u) = update { if let Err(v) = self.eval(u, loop_env.clone(), this.clone()) { return Flow::Throw(v); } }
                }
                Flow::Normal
            }
            Stmt::ForOf { name, iterable, body } => {
                let obj = match self.eval(iterable, env.clone(), this.clone()) { Ok(v) => v, Err(v) => return Flow::Throw(v) };
                let values = self.values(&obj);
                for value in values {
                    env.borrow_mut().define(name, value);
                    match self.exec(body, Env::new(Some(env.clone())), this.clone()) {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Flow::Return(v),
                        Flow::Throw(v) => return Flow::Throw(v),
                    }
                }
                Flow::Normal
            }
            Stmt::ForIn { name, iterable, body } => {
                let obj = match self.eval(iterable, env.clone(), this.clone()) { Ok(v) => v, Err(v) => return Flow::Throw(v) };
                let keys = self.keys(&obj);
                for k in keys {
                    loop_env_define(&env, name, Value::Str(k));
                    match self.exec(body, Env::new(Some(env.clone())), this.clone()) {
                        Flow::Normal | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Flow::Return(v),
                        Flow::Throw(v) => return Flow::Throw(v),
                    }
                }
                Flow::Normal
            }
            Stmt::Return(e) => {
                let v = match e { Some(e) => match self.eval(e, env, this) { Ok(v) => v, Err(v) => return Flow::Throw(v) }, None => Value::Undefined };
                Flow::Return(v)
            }
            Stmt::Break => Flow::Break,
            Stmt::Continue => Flow::Continue,
            Stmt::Throw(e) => match self.eval(e, env, this) { Ok(v) => Flow::Throw(v), Err(v) => Flow::Throw(v) },
            Stmt::Try { body, catch, finally } => {
                let result = self.exec_block(body, Env::new(Some(env.clone())), this.clone());
                let mut flow = match result {
                    Flow::Throw(v) => match catch {
                        Some((name, block)) => {
                            let cenv = Env::new(Some(env.clone()));
                            cenv.borrow_mut().define(name, v);
                            self.exec_block(block, cenv, this.clone())
                        }
                        None => Flow::Throw(v),
                    },
                    other => other,
                };
                if !finally.is_empty() {
                    match self.exec_block(finally, Env::new(Some(env)), this) {
                        Flow::Normal => {}
                        f => flow = f,
                    }
                }
                flow
            }
        }
    }

    fn values(&mut self, obj: &Value) -> Vec<Value> {
        match obj {
            Value::Object(o) => {
                let (kind, next, symbol_iterator) = {
                    let b = o.borrow();
                    (b.kind, b.props.get("next").cloned(), b.props.get("Symbol.iterator").cloned())
                };
                if kind == ObjKind::Plain {
                    let mut target = Value::Object(o.clone());
                    let mut next_fn = match next { Some(Value::Native(n)) => Some(n), _ => None };
                    if next_fn.is_none() {
                        if let Some(Value::Native(sym)) = symbol_iterator {
                            if let Ok(Value::Object(iterator)) = sym(self, &[], target.clone()) {
                                target = Value::Object(iterator.clone());
                                next_fn = match iterator.borrow().props.get("next").cloned() { Some(Value::Native(n)) => Some(n), _ => None };
                            }
                        }
                    }
                    if let Some(n) = next_fn {
                        let mut out = Vec::new();
                        for _ in 0..10000 {
                            let entry = match n(self, &[], target.clone()) { Ok(v) => v, Err(_) => break };
                            let Value::Object(e) = entry else { break };
                            let done = matches!(e.borrow().props.get("done"), Some(Value::Bool(true)));
                            if done { break; }
                            out.push(e.borrow().props.get("value").cloned().unwrap_or(Value::Undefined));
                        }
                        return out;
                    }
                }
                let b = o.borrow();
                match kind {
                    ObjKind::Array => {
                        let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                        (0..n).map(|i| b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined)).collect()
                    }
                    _ => b.props.values().filter(|v| !matches!(v, Value::Native(_))).cloned().collect(),
                }
            }
            Value::Str(s) => s.chars().map(|c| Value::Str(c.to_string())).collect(),
            _ => Vec::new(),
        }
    }

    fn keys(&self, obj: &Value) -> Vec<String> {
        match obj {
            Value::Object(o) => {
                let b = o.borrow();
                match b.kind {
                    ObjKind::Array => (0..to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize).map(|i| i.to_string()).collect(),
                    _ => b.props.keys().filter(|k| !k.starts_with('_')).cloned().collect(),
                }
            }
            Value::Str(s) => s.chars().enumerate().map(|(i, _)| i.to_string()).collect(),
            _ => Vec::new(),
        }
    }

    fn eval(&mut self, expr: &Expr, env: EnvRef, this: Value) -> Result<Value, Value> {
        self.depth += 1;
        if self.depth > 2000 { self.depth -= 1; return Err(Value::Str("stack overflow".into())); }
        let r = self.eval_inner(expr, env, this);
        self.depth -= 1;
        r
    }

    fn eval_inner(&mut self, expr: &Expr, env: EnvRef, this: Value) -> Result<Value, Value> {
        match expr {
            Expr::Num(v) => Ok(Value::Num(*v)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::RegexLit(p, f) => Ok(regex_value(p, f)),
            Expr::Bool(v) => Ok(Value::Bool(*v)),
            Expr::Null => Ok(Value::Null),
            Expr::This => Ok(this),
            Expr::Ident(name) => Ok(env.borrow().get(name).unwrap_or_else(|| self.get_prop(this.clone(), name).unwrap_or(Value::Undefined))),
            Expr::Array(items) => {
                let o = JsObject::new(ObjKind::Array);
                let mut count = 0usize;
                for e in items {
                    if let Expr::Spread(inner) = e {
                        let v = self.eval(inner, env.clone(), this.clone())?;
                        for value in self.values(&v) { o.borrow_mut().props.insert(count.to_string(), value); count += 1; }
                    } else {
                        let v = self.eval(e, env.clone(), this.clone())?;
                        o.borrow_mut().props.insert(count.to_string(), v);
                        count += 1;
                    }
                }
                o.borrow_mut().props.insert("length".into(), Value::Num(count as f64));
                Ok(Value::Object(o))
            }
            Expr::Object(props) => {
                let o = JsObject::new(ObjKind::Plain);
                for (k, e) in props {
                    if k == "..." {
                        if let Ok(Value::Object(source)) = self.eval(e, env.clone(), this.clone()) {
                            let entries: Vec<(String, Value)> = source.borrow().props.iter()
                                .filter(|(k, _)| !k.starts_with("__"))
                                .map(|(k, v)| (k.clone(), v.clone())).collect();
                            for (key, value) in entries { o.borrow_mut().props.insert(key, value); }
                        }
                    } else {
                        let v = self.eval(e, env.clone(), this.clone())?;
                        o.borrow_mut().props.insert(k.clone(), v);
                    }
                }
                Ok(Value::Object(o))
            }
            Expr::Generator { name: _, params, body } => {
                let f = Rc::new(Function { name: None, params: params.clone(), body: body.clone(), env: env.clone() });
                Ok(Value::Native(Rc::new(move |it, args, this| {
                    it.yield_stack.push(Vec::new());
                    let _ = it.call_value(&Value::Func(f.clone()), this, args);
                    let values = it.yield_stack.pop().unwrap_or_default();
                    Ok(iterator_object(values))
                })))
            }
            Expr::Yield(value) => {
                let v = match value { Some(e) => self.eval(e, env, this)?, None => Value::Undefined };
                if let Some(stack) = self.yield_stack.last_mut() {
                    if stack.len() < 10000 { stack.push(v.clone()); }
                }
                Ok(v)
            }
            Expr::Function { name: _, params, body } => Ok(Value::Func(Rc::new(Function {
                name: None, params: params.clone(), body: body.clone(), env: env.clone(),
            }))),
            Expr::Arrow { params, body } => Ok(Value::Func(Rc::new(Function {
                name: None, params: params.clone(),
                body: match body { ArrowBody::Expr(e) => vec![Stmt::Return(Some((**e).clone()))], ArrowBody::Block(b) => b.clone() },
                env: env.clone(),
            }))),
            Expr::Unary { op, expr } => {
                let v = self.eval(expr, env, this)?;
                Ok(match op.as_str() {
                    "!" => Value::Bool(!truthy(&v)),
                    "-" => Value::Num(-to_num(&v)),
                    "+" => Value::Num(to_num(&v)),
                    "~" => Value::Num((!(to_num(&v) as i64)) as f64),
                    "typeof" => Value::Str(match v {
                        Value::Undefined => "undefined", Value::Null => "object", Value::Bool(_) => "boolean",
                        Value::Num(_) => "number", Value::Str(_) => "string", Value::Func(_) | Value::Native(_) => "function", _ => "object",
                    }.into()),
                    "void" => Value::Undefined,
                    _ => Value::Undefined,
                })
            }
            Expr::Update { op, expr, prefix } => {
                let old = self.eval(expr, env.clone(), this.clone())?;
                let delta = if op == "++" { 1.0 } else { -1.0 };
                let new = Value::Num(to_num(&old) + delta);
                self.assign(expr, new.clone(), env, this)?;
                Ok(if *prefix { new } else { old })
            }
            Expr::Binary { op, left, right } => {
                let l = self.eval(left, env.clone(), this.clone())?;
                if op == "&&" { return if truthy(&l) { self.eval(right, env, this) } else { Ok(l) }; }
                if op == "||" { return if truthy(&l) { Ok(l) } else { self.eval(right, env, this) }; }
                let r = self.eval(right, env, this)?;
                binary_op(op, &l, &r)
            }
            Expr::Logical { op, left, right } => {
                let l = self.eval(left, env.clone(), this.clone())?;
                match op.as_str() {
                    "&&" => if truthy(&l) { self.eval(right, env, this) } else { Ok(l) },
                    "||" => if truthy(&l) { Ok(l) } else { self.eval(right, env, this) },
                    _ => if truthy(&l) { Ok(l) } else { self.eval(right, env, this) },
                }
            }
            Expr::Assign { op, left, right } => {
                if matches!(op.as_str(), "??=" | "||=" | "&&=") {
                    let current = self.eval(left, env.clone(), this.clone())?;
                    let assign = match op.as_str() {
                        "??=" => matches!(current, Value::Undefined | Value::Null),
                        "||=" => !truthy(&current),
                        _ => truthy(&current),
                    };
                    if !assign { return Ok(current); }
                    let value = self.eval(right, env.clone(), this.clone())?;
                    self.assign(left, value.clone(), env, this)?;
                    return Ok(value);
                }
                let r = self.eval(right, env.clone(), this.clone())?;
                let value = if op == "=" { r } else {
                    let l = self.eval(left, env.clone(), this.clone())?;
                    binary_op(&op[..op.len() - 1], &l, &r)?
                };
                self.assign(left, value.clone(), env, this)?;
                Ok(value)
            }
            Expr::Conditional { cond, then, otherwise } => {
                let c = self.eval(cond, env.clone(), this.clone())?;
                if truthy(&c) { self.eval(then, env, this) } else { self.eval(otherwise, env, this) }
            }
            Expr::Sequence(items) => {
                let mut v = Value::Undefined;
                for e in items { v = self.eval(e, env.clone(), this.clone())?; }
                Ok(v)
            }
            Expr::Member { obj, prop, .. } => {
                let o = self.eval(obj, env, this)?;
                if matches!(o, Value::Undefined | Value::Null) { return Ok(Value::Undefined); }
                self.get_prop(o, prop).ok_or_else(|| Value::Str(format!("undefined property {prop}")))
            }
            Expr::Index { obj, index } => {
                let o = self.eval(obj, env.clone(), this.clone())?;
                if matches!(o, Value::Undefined | Value::Null) { return Ok(Value::Undefined); }
                let k = to_string(&self.eval(index, env, this)?);
                self.get_prop(o, &k).ok_or_else(|| Value::Str(format!("undefined property {k}")))
            }
            Expr::OptionalMember { obj, prop, .. } => {
                let o = self.eval(obj, env, this)?;
                if matches!(o, Value::Undefined | Value::Null) { return Ok(Value::Undefined); }
                self.get_prop(o, prop).ok_or_else(|| Value::Str(format!("undefined property {prop}")))
            }
            Expr::OptionalIndex { obj, index } => {
                let o = self.eval(obj, env.clone(), this.clone())?;
                if matches!(o, Value::Undefined | Value::Null) { return Ok(Value::Undefined); }
                let k = to_string(&self.eval(index, env, this)?);
                self.get_prop(o, &k).ok_or_else(|| Value::Str(format!("undefined property {k}")))
            }
            Expr::OptionalCall { callee, args } => {
                let (f, recv) = self.resolve_call(callee, env.clone(), this.clone())?;
                if matches!(f, Value::Undefined | Value::Null) { return Ok(Value::Undefined); }
                let mut vals = Vec::new();
                for a in args {
                    if let Expr::Spread(inner) = a {
                        let v = self.eval(inner, env.clone(), this.clone())?;
                        vals.extend(self.values(&v));
                    } else { vals.push(self.eval(a, env.clone(), this.clone())?); }
                }
                self.call_value(&f, recv, &vals)
            }
            Expr::Spread(inner) => self.eval(inner, env, this),
            Expr::Template(parts) => {
                let mut out = String::new();
                for part in parts { out.push_str(&to_string(&self.eval(part, env.clone(), this.clone())?)); }
                Ok(Value::Str(out))
            }
            Expr::Call { callee, args } => {
                let (f, recv) = self.resolve_call(callee, env.clone(), this.clone())?;
                let mut vals = Vec::new();
                for a in args {
                    if let Expr::Spread(inner) = a {
                        let v = self.eval(inner, env.clone(), this.clone())?;
                        vals.extend(self.values(&v));
                    } else { vals.push(self.eval(a, env.clone(), this.clone())?); }
                }
                self.call_value(&f, recv, &vals)
            }
            Expr::New { callee, args } => {
                let f = self.eval(callee, env.clone(), this.clone())?;
                let mut vals = Vec::new();
                for a in args {
                    if let Expr::Spread(inner) = a {
                        let v = self.eval(inner, env.clone(), this.clone())?;
                        vals.extend(self.values(&v));
                    } else { vals.push(self.eval(a, env.clone(), this.clone())?); }
                }
                match &f {
                    Value::Func(_fun) => {
                        let obj = Value::Object(JsObject::new(ObjKind::Plain));
                        self.call_value(&f, obj.clone(), &vals)?;
                        Ok(obj)
                    }
                    Value::Native(n) => n(self, &vals, Value::Undefined),
                    Value::Object(o) => {
                        let constructor = { o.borrow().props.get("__construct").cloned() };
                        match constructor {
                            Some(Value::Native(n)) => n(self, &vals, Value::Undefined),
                            _ => Err(Value::Str("not a constructor".into())),
                        }
                    }
                    _ => Err(Value::Str("not a constructor".into())),
                }
            }
        }
    }

    fn assign(&mut self, expr: &Expr, value: Value, env: EnvRef, this: Value) -> Result<(), Value> {
        match expr {
            Expr::Ident(name) => { env.borrow_mut().set(name, value); Ok(()) }
            Expr::Member { obj, prop, .. } => {
                let o = self.eval(obj, env, this)?;
                self.set_prop(o, prop, value);
                Ok(())
            }
            Expr::Index { obj, index } => {
                let o = self.eval(obj, env.clone(), this.clone())?;
                let k = to_string(&self.eval(index, env, this)?);
                self.set_prop(o, &k, value);
                Ok(())
            }
            _ => Err(Value::Str("invalid assignment target".into())),
        }
    }

    fn resolve_call(&mut self, callee: &Expr, env: EnvRef, this: Value) -> Result<(Value, Value), Value> {
        let is_super = |node: &Expr| matches!(node, Expr::Ident(name) if name == "super");
        match callee {
            Expr::Member { obj, prop, .. } | Expr::OptionalMember { obj, prop, .. } => {
                let o = self.eval(obj, env, this.clone())?;
                if matches!(o, Value::Undefined | Value::Null) { return Ok((Value::Undefined, Value::Undefined)); }
                let f = self.get_prop(o.clone(), prop).ok_or_else(|| Value::Str(format!("undefined property {prop}")))?;
                let recv = if is_super(obj) { this } else { o };
                Ok((f, recv))
            }
            Expr::Index { obj, index } | Expr::OptionalIndex { obj, index } => {
                let o = self.eval(obj, env.clone(), this.clone())?;
                if matches!(o, Value::Undefined | Value::Null) { return Ok((Value::Undefined, Value::Undefined)); }
                let key = to_string(&self.eval(index, env, this.clone())?);
                let f = self.get_prop(o.clone(), &key).ok_or_else(|| Value::Str(format!("undefined property {key}")))?;
                let recv = if is_super(obj) { this } else { o };
                Ok((f, recv))
            }
            _ => Ok((self.eval(callee, env, this)?, Value::Undefined)),
        }
    }

    pub fn call_value(&mut self, f: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        match f {
            Value::Func(fun) => {
                let local = Env::new(Some(fun.env.clone()));
                for (i, p) in fun.params.iter().enumerate() {
                    if let Some(name) = p.strip_prefix("...") {
                        local.borrow_mut().define(name, Value::Object(array_of(args.get(i..).unwrap_or(&[]).to_vec())));
                    } else {
                        local.borrow_mut().define(p, args.get(i).cloned().unwrap_or(Value::Undefined));
                    }
                }
                local.borrow_mut().define("arguments", {
                    let o = JsObject::new(ObjKind::Array);
                    for (i, a) in args.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), a.clone()); }
                    o.borrow_mut().props.insert("length".into(), Value::Num(args.len() as f64));
                    Value::Object(o)
                });
                match self.exec_block(&fun.body, local, this) {
                    Flow::Return(v) => Ok(v),
                    Flow::Throw(v) => Err(v),
                    _ => Ok(Value::Undefined),
                }
            }
            Value::Native(n) => n(self, args, this),
            _ => Err(Value::Str("not a function".into())),
        }
    }

    fn primitive_then(value: Value) -> NativeFn {
        Rc::new(move |it, a, _| {
            let result = match a.first() {
                Some(f) => it.call_value(f, Value::Undefined, &[value.clone()])?,
                None => value.clone(),
            };
            Ok(promise_of(result))
        })
    }

    fn get_prop(&mut self, v: Value, key: &str) -> Option<Value> {
        match &v {
            Value::Str(s) => {
                if key == "then" { return Some(Value::Native(Self::primitive_then(v.clone()))); }
                return string_prop(s, key);
            }
            Value::Num(n) => {
                if key == "then" { return Some(Value::Native(Self::primitive_then(v.clone()))); }
                if key == "toFixed" {
                    let value = *n;
                    return Some(Value::Native(Rc::new(move |_, a, _| {
                        let digits = a.first().map(to_num).unwrap_or(0.0).clamp(0.0, 100.0) as usize;
                        Ok(Value::Str(format!("{value:.digits$}")))
                    })));
                }
                return None;
            }
            Value::Bool(_) => {
                if key == "then" { return Some(Value::Native(Self::primitive_then(v.clone()))); }
                return None;
            }
            Value::Object(o) => {
                let b = o.borrow();
                match b.kind {
                    ObjKind::Dom(id) => return self.dom_prop(id, key),
                    ObjKind::Style(id) => return self.style_prop(id, key),
                    ObjKind::ClassList(id) => return self.classlist_prop(id, key),
                    ObjKind::Document => return self.document_prop(key),
                    ObjKind::Window => {
                        if key == "getComputedStyle" {
                            return Some(Value::Native(Rc::new(|it, a, _| {
                                let Some(Value::Object(o)) = a.first() else { return Ok(Value::Null) };
                                let ObjKind::Dom(id) = o.borrow().kind else { return Ok(Value::Null) };
                                Ok(it.computed_style_object(id))
                            })));
                        }
                        if key == "matchMedia" {
                            return Some(Value::Native(Rc::new(|_, a, _| {
                                let query = a.first().map(to_string).unwrap_or_default();
                                let width = 1024.0f64;
                                let mut matches = true;
                                if let Some(rest) = query.split("min-width").nth(1) {
                                    let value = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect::<String>().parse::<f64>().unwrap_or(0.0);
                                    matches &= width >= value;
                                }
                                if let Some(rest) = query.split("max-width").nth(1) {
                                    let value = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect::<String>().parse::<f64>().unwrap_or(f64::MAX);
                                    matches &= width <= value;
                                }
                                let o = JsObject::new(ObjKind::Plain);
                                o.borrow_mut().props.insert("media".into(), Value::Str(query));
                                o.borrow_mut().props.insert("matches".into(), Value::Bool(matches));
                                Ok(Value::Object(o))
                            })));
                        }
                        if key == "addEventListener" {
                            return Some(Value::Native(Rc::new(|it, a, _| {
                                if let (Some(t), Some(Value::Func(f))) = (a.first(), a.get(1)) {
                                    it.listeners.push((0, to_string(t), Value::Func(f.clone())));
                                }
                                Ok(Value::Undefined)
                            })));
                        }
                        if key == "innerWidth" { return Some(Value::Num(1024.0)); }
                        if key == "innerHeight" { return Some(Value::Num(768.0)); }
                        if key == "devicePixelRatio" { return Some(Value::Num(1.0)); }
                        if key == "location" { return b.props.get(key).cloned(); }
                        if let Some(p) = b.props.get(key) { return Some(p.clone()); }
                        return self.global.borrow().get(key);
                    }
                    ObjKind::Console => {
                        if key == "log" || key == "error" || key == "warn" || key == "info" {
                            let k = key.to_string();
                            return Some(Value::Native(Rc::new(move |it, a, _| {
                                let msg = a.iter().map(to_string).collect::<Vec<_>>().join(" ");
                                it.logs.push(format!("{k}: {msg}"));
                                Ok(Value::Undefined)
                            })));
                        }
                    }
                    ObjKind::Math => {
                        if key == "PI" { return Some(Value::Num(std::f64::consts::PI)); }
                        if key == "E" { return Some(Value::Num(std::f64::consts::E)); }
                        if let Some(f) = math_prop(key) { return Some(Value::Native(f)); }
                    }
                    ObjKind::Location => return self.location_prop(key),
                    ObjKind::Event | ObjKind::CanvasCtx(_) => return b.props.get(key).cloned(),
                    ObjKind::Array => {
                        if key == "Symbol.iterator" {
                            let values: Vec<Value> = (0..to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize)
                                .map(|i| b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined)).collect();
                            return Some(Value::Native(Rc::new(move |_, _, _| Ok(iterator_object(values.clone())))));
                        }
                        if let Some(p) = b.props.get(key) { return Some(p.clone()); }
                        if let Some(f) = array_prop(key) { return Some(Value::Native(f)); }
                    }
                    ObjKind::Plain => {
                        let proxy = {
                            let b = o.borrow();
                            (b.props.get("__proxy_target").cloned(), b.props.get("__proxy_handler").cloned())
                        };
                        if !matches!(key, "__proxy_target" | "__proxy_handler") {
                            if let (Some(Value::Object(target)), Some(Value::Object(handler))) = proxy {
                                drop(b);
                                let trap = { handler.borrow().props.get("get").cloned() };
                                return match trap {
                                    Some(Value::Native(f)) => f(self, &[Value::Object(target), Value::Str(key.into()), v.clone()], Value::Object(handler)).ok(),
                                    Some(f) => self.call_value(&f, Value::Object(handler), &[Value::Object(target), Value::Str(key.into()), v.clone()]).ok(),
                                    None => self.get_prop(Value::Object(target), key),
                                };
                            }
                        }
                        let (kind, buffer) = {
                            let b = o.borrow();
                            (b.props.get("__kind").and_then(|v| match v { Value::Str(s) => Some(s.clone()), _ => None }), b.props.get("__buffer").cloned())
                        };
                        if key == "buffer" {
                            if let Some(buffer) = buffer { return Some(buffer); }
                        }
                        if let Some(kind) = kind {
                            if element_size(&kind) > 0 && key.chars().all(|c| c.is_ascii_digit()) {
                                if let Ok(index) = key.parse::<usize>() {
                                    if let Some(Value::Object(buf)) = buffer {
                                        let bytes = match buf.borrow().props.get("__bytes") { Some(Value::Str(s)) => string_to_bytes(s), _ => Vec::new() };
                                        return Some(Value::Num(typed_decode(&kind, &bytes, index)));
                                    }
                                }
                            }
                        }
                        let b = o.borrow();
                        if key == "Symbol.iterator" && b.props.contains_key("next") {
                            return Some(Value::Native(Rc::new(move |_, _, this| Ok(this))));
                        }
                        if let Some(p) = b.props.get(key) { return Some(p.clone()); }
                        if key != "__proto__" {
                            let parent = b.props.get("__proto__").cloned();
                            drop(b);
                            if let Some(Value::Object(proto)) = parent {
                                return self.get_prop(Value::Object(proto), key);
                            }
                        }
                    }
                }
            }
            Value::Native(_) => {
                if key == "iterator" { return Some(Value::Str("Symbol.iterator".into())); }
                if key == "isFinite" {
                    return Some(Value::Native(Rc::new(|_, a, _| {
                        Ok(Value::Bool(a.first().map(to_num).map(|n| n.is_finite()).unwrap_or(false)))
                    })));
                }
                if key == "isInteger" {
                    return Some(Value::Native(Rc::new(|_, a, _| {
                        Ok(Value::Bool(a.first().map(to_num).map(|n| n.is_finite() && n.fract() == 0.0).unwrap_or(false)))
                    })));
                }
                if key == "isArray" {
                    return Some(Value::Native(Rc::new(|_, a, _| {
                        Ok(Value::Bool(matches!(a.first(), Some(Value::Object(o)) if o.borrow().kind == ObjKind::Array)))
                    })));
                }
            }
            _ => {}
        }
        None
    }

    fn set_prop(&mut self, v: Value, key: &str, value: Value) {
        if let Value::Object(o) = &v {
            let kind = o.borrow().kind;
            match kind {
                ObjKind::Document if key == "cookie" => { self.cookies = to_string(&value); }
                ObjKind::Document if key == "title" => { self.title = to_string(&value); }
                ObjKind::Dom(id) => self.set_dom_prop(id, key, value),
                ObjKind::Style(id) => {
                    let mut decls = parse_declarations_public(self.dom.attr(id, "style").unwrap_or(""));
                    let prop = key.to_string();
                    let val = to_string(&value);
                    if let Some(d) = decls.iter_mut().find(|(k, _)| k == &prop) { d.1 = val; }
                    else { decls.push((prop, val)); }
                    let css = decls.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join(";");
                    self.dom.set_attr(id, "style", &css);
                }
                ObjKind::Location => {
                    if key == "href" {
                        let href = to_string(&value);
                        self.location = href.clone();
                        self.pending_navigation = Some(href);
                    }
                }
                ObjKind::CanvasCtx(id) => {
                    if let Value::Object(o) = &v {
                        o.borrow_mut().props.insert(key.into(), value.clone());
                    }
                    let cmd = match key {
                        "fillStyle" => ferrum_css::parse_color(&to_string(&value)).map(CanvasCommand::SetFillStyle),
                        "strokeStyle" => ferrum_css::parse_color(&to_string(&value)).map(CanvasCommand::SetStrokeStyle),
                        "lineWidth" => Some(CanvasCommand::SetLineWidth(to_num(&value))),
                        "font" => Some(CanvasCommand::SetFont(to_string(&value))),
                        _ => None,
                    };
                    if let Some(cmd) = cmd { self.canvas_commands.push((id, cmd)); }
                }
                ObjKind::Plain => {
                    let proxy = {
                        let b = o.borrow();
                        (b.props.get("__proxy_target").cloned(), b.props.get("__proxy_handler").cloned())
                    };
                    if let (Some(Value::Object(target)), Some(Value::Object(handler))) = proxy {
                        let trap = { handler.borrow().props.get("set").cloned() };
                        match trap {
                            Some(Value::Native(f)) => { let _ = f(self, &[Value::Object(target), Value::Str(key.into()), value], Value::Object(handler)); }
                            Some(f) => { let _ = self.call_value(&f, Value::Object(handler), &[Value::Object(target), Value::Str(key.into()), value]); }
                            None => self.set_prop(Value::Object(target), key, value),
                        }
                        return;
                    }
                    let frozen = matches!(o.borrow().props.get("__frozen"), Some(Value::Bool(true)));
                    let sealed = matches!(o.borrow().props.get("__sealed"), Some(Value::Bool(true)));
                    if frozen || (sealed && !o.borrow().props.contains_key(key)) { return; }
                    let kind = { o.borrow().props.get("__kind").and_then(|v| match v { Value::Str(s) => Some(s.clone()), _ => None }) };
                    if let Some(kind) = kind {
                        if element_size(&kind) > 0 && key.chars().all(|c| c.is_ascii_digit()) {
                            if let (Ok(index), Some(Value::Object(buf))) = (key.parse::<usize>(), o.borrow().props.get("__buffer").cloned()) {
                                let bytes = match buf.borrow().props.get("__bytes") { Some(Value::Str(s)) => string_to_bytes(s), _ => Vec::new() };
                                let mut raw = bytes;
                                typed_encode(&kind, &mut raw, index, to_num(&value));
                                buf.borrow_mut().props.insert("__bytes".into(), Value::Str(bytes_to_string(&raw)));
                                return;
                            }
                        }
                    }
                    o.borrow_mut().props.insert(key.to_string(), value);
                }
                ObjKind::Array => {
                    if key == "length" {
                        let n = to_num(&value) as usize;
                        let mut b = o.borrow_mut();
                        b.props.retain(|k, _| k.parse::<usize>().map(|i| i < n).unwrap_or(true));
                        b.props.insert("length".into(), Value::Num(n as f64));
                        return;
                    }
                    o.borrow_mut().props.insert(key.to_string(), value);
                }
                _ => { o.borrow_mut().props.insert(key.to_string(), value); }
            }
        } else if let Value::Func(_) = &v {
            let _ = (key, value);
        }
    }

    fn location_value(&self) -> Value {
        self.global.borrow().get("location").unwrap_or(Value::Undefined)
    }

    fn location_prop(&self, key: &str) -> Option<Value> {
        let url = ferrum_url::Url::parse(&self.location).ok();
        Some(match key {
            "href" => Value::Str(self.location.clone()),
            "protocol" => Value::Str(url.as_ref().map(|u| format!("{}:", u.scheme)).unwrap_or_default()),
            "host" => Value::Str(url.as_ref().map(|u| u.host_str()).unwrap_or_default()),
            "hostname" => Value::Str(url.as_ref().map(|u| u.host.as_str().trim_matches(['[', ']']).to_string()).unwrap_or_default()),
            "pathname" => Value::Str(url.as_ref().map(|u| u.path.clone()).unwrap_or_default()),
            "search" => Value::Str(url.as_ref().and_then(|u| u.query.clone()).map(|q| format!("?{q}")).unwrap_or_default()),
            "hash" => Value::Str(url.as_ref().and_then(|u| u.fragment.clone()).map(|f| format!("#{f}")).unwrap_or_default()),
            "reload" => Value::Native(Rc::new(|it, _, _| { it.pending_navigation = Some(it.location.clone()); Ok(Value::Undefined) })),
            _ => return None,
        })
    }

    fn document_prop(&mut self, key: &str) -> Option<Value> {
        match key {
            "body" => self.dom.query_selector("body").map(|id| self.dom_value(id)),
            "documentElement" => self.dom.document_element().map(|id| self.dom_value(id)),
            "title" => Some(Value::Str(if self.title.is_empty() { self.dom.title() } else { self.title.clone() })),
            "URL" => Some(Value::Str(self.location.clone())),
            "cookie" => Some(Value::Str(self.cookies.clone())),
            "location" => Some(self.location_value()),
            "referrer" => Some(Value::Str(String::new())),
            "readyState" => Some(Value::Str("complete".into())),
            "hidden" => Some(Value::Bool(false)),
            "visibilityState" => Some(Value::Str("visible".into())),
            "getElementById" => Some(Value::Native(Rc::new(|it, a, _| {
                let id = a.first().map(to_string).unwrap_or_default();
                Ok(it.dom.by_id(&id).map(|n| it.dom_value(n)).unwrap_or(Value::Null))
            }))),
            "querySelector" => Some(Value::Native(Rc::new(|it, a, _| {
                let s = a.first().map(to_string).unwrap_or_default();
                Ok(it.dom.query_selector(&s).map(|n| it.dom_value(n)).unwrap_or(Value::Null))
            }))),
            "querySelectorAll" => Some(Value::Native(Rc::new(|it, a, _| {
                let s = a.first().map(to_string).unwrap_or_default();
                let ids = it.dom.query_selector_all(&s);
                let o = JsObject::new(ObjKind::Array);
                for (i, id) in ids.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), it.dom_value(*id)); }
                o.borrow_mut().props.insert("length".into(), Value::Num(ids.len() as f64));
                Ok(Value::Object(o))
            }))),
            "createElement" => Some(Value::Native(Rc::new(|it, a, _| {
                let tag = a.first().map(to_string).unwrap_or_else(|| "div".into());
                let id = it.dom.create(ferrum_html::NodeKind::Element { tag, attrs: Vec::new() });
                Ok(it.dom_value(id))
            }))),
            "evaluate" => Some(Value::Native(Rc::new(|it, a, _| {
                let expr = a.first().map(to_string).unwrap_or_default();
                let context = match a.get(1) { Some(Value::Object(o)) => match o.borrow().kind { ObjKind::Dom(n) => n, _ => it.dom.root }, _ => it.dom.root };
                Ok(xpath_evaluate(it, context, &expr))
            }))),
            "createDocumentFragment" => Some(Value::Native(Rc::new(|it, _, _| {
                let id = it.dom.create(ferrum_html::NodeKind::Element {
                    tag: "#document-fragment".into(),
                    attrs: vec![ferrum_html::Attr("style".into(), "display:none".into())],
                });
                Ok(it.dom_value(id))
            }))),
            "createTextNode" => Some(Value::Native(Rc::new(|it, a, _| {
                let text = a.first().map(to_string).unwrap_or_default();
                let id = it.dom.create(ferrum_html::NodeKind::Text(text));
                Ok(it.dom_value(id))
            }))),
            "addEventListener" => Some(Value::Native(Rc::new(|it, a, _| {
                if let (Some(t), Some(Value::Func(f))) = (a.first(), a.get(1)) {
                    let capture = matches!(a.get(2), Some(Value::Bool(true)))
                        || matches!(a.get(2), Some(Value::Object(o)) if matches!(o.borrow().props.get("capture"), Some(Value::Bool(true))));
                    if capture { it.capture_listeners.push((0, to_string(t), Value::Func(f.clone()))); }
                    else { it.listeners.push((0, to_string(t), Value::Func(f.clone()))); }
                }
                Ok(Value::Undefined)
            }))),
            "write" => Some(Value::Native(Rc::new(|it, a, _| {
                let html = a.iter().map(to_string).collect::<Vec<_>>().join("");
                if let Some(body) = it.dom.query_selector("body") { parse_fragment(&html, &mut it.dom, body); }
                Ok(Value::Undefined)
            }))),
            _ => None,
        }
    }

    fn dom_prop(&mut self, id: NodeId, key: &str) -> Option<Value> {
        match key {
            "textContent" | "innerText" => Some(Value::Str(self.dom.text_content(id))),
            "innerHTML" => Some(Value::Str(self.dom.serialize(id))),
            "className" => Some(Value::Str(self.dom.attr(id, "class").unwrap_or("").to_string())),
            "id" => Some(Value::Str(self.dom.attr(id, "id").unwrap_or("").to_string())),
            "tagName" => Some(Value::Str(self.dom.tag(id).unwrap_or("").to_ascii_uppercase())),
            "nodeName" => Some(Value::Str(if id == self.dom.root { "#document".into() } else { self.dom.tag(id).unwrap_or("#text").to_ascii_uppercase() })),
            "href" => Some(Value::Str(self.dom.attr(id, "href").unwrap_or("").to_string())),
            "src" => Some(Value::Str(self.dom.attr(id, "src").unwrap_or("").to_string())),
            "value" => Some(Value::Str(self.dom.attr(id, "value").unwrap_or("").to_string())),
            "checked" => Some(Value::Bool(self.dom.attr(id, "checked").is_some())),
            "style" => Some(Value::Object(JsObject::new(ObjKind::Style(id)))),
            "classList" => Some(Value::Object(JsObject::new(ObjKind::ClassList(id)))),
            "onclick" => Some(self.onclick.get(&id).cloned().unwrap_or(Value::Null)),
            "appendChild" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let Some(Value::Object(child)) = a.first() {
                    let cid = match child.borrow().kind { ObjKind::Dom(c) => c, _ => return Ok(Value::Null) };
                    it.dom.append_child(id, cid);
                    it.record_mutation(id, "childList", "", String::new(), String::new(), vec![cid], Vec::new());
                    return Ok(Value::Object(child.clone()));
                }
                Ok(Value::Undefined)
            }))),
            "removeChild" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let Some(Value::Object(child)) = a.first() {
                    if let ObjKind::Dom(c) = child.borrow().kind {
                        it.dom.remove(c);
                        it.record_mutation(id, "childList", "", String::new(), String::new(), Vec::new(), vec![c]);
                    }
                }
                Ok(Value::Undefined)
            }))),
            "remove" => Some(Value::Native(Rc::new(move |it, _, _| {
                let parent = it.dom.nodes[id].parent;
                it.dom.remove(id);
                if let Some(p) = parent { it.record_mutation(p, "childList", "", String::new(), String::new(), Vec::new(), vec![id]); }
                Ok(Value::Undefined)
            }))),
            "setAttribute" => Some(Value::Native(Rc::new(move |it, a, _| {
                let k = a.first().map(to_string).unwrap_or_default();
                let v = a.get(1).map(to_string).unwrap_or_default();
                let old = it.dom.attr(id, &k).unwrap_or("").to_string();
                it.dom.set_attr(id, &k, &v);
                it.record_mutation(id, "attributes", &k, old, v, Vec::new(), Vec::new());
                Ok(Value::Undefined)
            }))),
            "outerHTML" => Some(Value::Str(self.dom.serialize(id))),
            "hasAttribute" | "removeAttribute" | "toggleAttribute" => {
                let mode = key.to_string();
                Some(Value::Native(Rc::new(move |it, a, _| {
                    let name = a.first().map(to_string).unwrap_or_default();
                    let exists = it.dom.attr(id, &name).is_some();
                    match mode.as_str() {
                        "hasAttribute" => return Ok(Value::Bool(exists)),
                        "removeAttribute" => {
                            if exists {
                                let old = it.dom.attr(id, &name).unwrap_or("").to_string();
                                if let ferrum_html::NodeKind::Element { attrs, .. } = &mut it.dom.nodes[id].kind {
                                    attrs.retain(|attr| attr.0 != name);
                                }
                                it.record_mutation(id, "attributes", &name, old, String::new(), Vec::new(), Vec::new());
                            }
                        }
                        _ => {
                            let force = a.get(1).map(truthy);
                            let add = force.unwrap_or(!exists);
                            if add && !exists {
                                it.dom.set_attr(id, &name, "");
                                it.record_mutation(id, "attributes", &name, String::new(), String::new(), Vec::new(), Vec::new());
                            } else if !add && exists {
                                if let ferrum_html::NodeKind::Element { attrs, .. } = &mut it.dom.nodes[id].kind {
                                    attrs.retain(|attr| attr.0 != name);
                                }
                                it.record_mutation(id, "attributes", &name, String::new(), String::new(), Vec::new(), Vec::new());
                            }
                            return Ok(Value::Bool(add));
                        }
                    }
                    Ok(Value::Undefined)
                })))
            }
            "getAttributeNS" => Some(Value::Native(Rc::new(move |it, a, _| {
                let ns = a.first().map(to_string).unwrap_or_default();
                let name = a.get(1).map(to_string).unwrap_or_default();
                let qualified = if ns.is_empty() { name } else { format!("{ns}:{name}") };
                Ok(it.dom.attr(id, &qualified).map(|v| Value::Str(v.to_string())).unwrap_or(Value::Null))
            }))),
            "insertAdjacentHTML" => Some(Value::Native(Rc::new(move |it, a, _| {
                let position = a.first().map(to_string).unwrap_or_default();
                let html = a.get(1).map(to_string).unwrap_or_default();
                let parent = if matches!(position.as_str(), "beforebegin" | "afterend") {
                    it.dom.nodes[id].parent.unwrap_or(it.dom.root)
                } else { id };
                let before = it.dom.nodes[parent].children.len();
                parse_fragment(&html, &mut it.dom, parent);
                let added: Vec<NodeId> = it.dom.nodes[parent].children[before..].to_vec();
                match position.as_str() {
                    "beforebegin" => {
                        for node in added.iter().copied() { it.dom.insert_before(parent, node, Some(id)); }
                    }
                    "afterend" => {
                        let after = it.dom.next_element_sibling(id);
                        for node in added.iter().copied() { it.dom.insert_before(parent, node, after); }
                    }
                    "afterbegin" => {
                        for node in added.iter().rev().copied() { it.dom.insert_before(id, node, it.dom.child_nodes(id).first().copied()); }
                    }
                    _ => {}
                }
                it.record_mutation(parent, "childList", "", String::new(), String::new(), added.clone(), Vec::new());
                Ok(Value::Undefined)
            }))),
            "getAttribute" => Some(Value::Native(Rc::new(move |it, a, _| {
                let k = a.first().map(to_string).unwrap_or_default();
                Ok(it.dom.attr(id, &k).map(|v| Value::Str(v.to_string())).unwrap_or(Value::Null))
            }))),
            "addEventListener" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let (Some(t), Some(Value::Func(f))) = (a.first(), a.get(1)) {
                    let capture = matches!(a.get(2), Some(Value::Bool(true)))
                        || matches!(a.get(2), Some(Value::Object(o)) if matches!(o.borrow().props.get("capture"), Some(Value::Bool(true))));
                    if capture { it.capture_listeners.push((id, to_string(t), Value::Func(f.clone()))); }
                    else { it.listeners.push((id, to_string(t), Value::Func(f.clone()))); }
                }
                Ok(Value::Undefined)
            }))),
            "querySelector" => Some(Value::Native(Rc::new(move |it, a, _| {
                let s = a.first().map(to_string).unwrap_or_default();
                let all = it.dom.query_selector_all(&s);
                // Prefer a descendant of this element.
                let found = all.into_iter().find(|&n| is_descendant(&it.dom, id, n)).or_else(|| it.dom.query_selector(&s));
                Ok(found.map(|n| it.dom_value(n)).unwrap_or(Value::Null))
            }))),
            "contains" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let Some(Value::Object(o)) = a.first() {
                    if let ObjKind::Dom(c) = o.borrow().kind { return Ok(Value::Bool(is_descendant(&it.dom, id, c) || c == id)); }
                }
                Ok(Value::Bool(false))
            }))),
            "click" => Some(Value::Native(Rc::new(move |it, _, _| { it.dispatch(id, "click").map_err(Value::Str)?; Ok(Value::Undefined) }))),
            "children" | "childNodes" => {
                let elements_only = key == "children";
                let ids: Vec<NodeId> = if elements_only { self.dom.element_children(id) } else { self.dom.child_nodes(id) };
                let values = ids.iter().map(|&n| self.dom_value(n)).collect();
                Some(Value::Object(array_of(values)))
            }
            "firstElementChild" => Some(self.dom.first_element_child(id).map(|n| self.dom_value(n)).unwrap_or(Value::Null)),
            "lastElementChild" => Some(self.dom.last_element_child(id).map(|n| self.dom_value(n)).unwrap_or(Value::Null)),
            "firstChild" => Some(self.dom.child_nodes(id).first().map(|&n| self.dom_value(n)).unwrap_or(Value::Null)),
            "lastChild" => Some(self.dom.child_nodes(id).last().map(|&n| self.dom_value(n)).unwrap_or(Value::Null)),
            "parentElement" => Some(self.dom.parent_element(id).map(|n| self.dom_value(n)).unwrap_or(Value::Null)),
            "parentNode" => Some(self.dom.nodes[id].parent.map(|n| self.dom_value(n)).unwrap_or(Value::Null)),
            "nextElementSibling" => Some(self.dom.next_element_sibling(id).map(|n| self.dom_value(n)).unwrap_or(Value::Null)),
            "previousElementSibling" => Some(self.dom.previous_element_sibling(id).map(|n| self.dom_value(n)).unwrap_or(Value::Null)),
            "insertBefore" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let Some(Value::Object(child)) = a.first() {
                    if let ObjKind::Dom(cid) = child.borrow().kind {
                        let before = match a.get(1) { Some(Value::Object(o)) => match o.borrow().kind { ObjKind::Dom(n) => Some(n), _ => None }, _ => None };
                        it.dom.insert_before(id, cid, before);
                        it.record_mutation(id, "childList", "", String::new(), String::new(), vec![cid], Vec::new());
                        return Ok(Value::Object(child.clone()));
                    }
                }
                Ok(Value::Undefined)
            }))),
            "replaceChild" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let (Some(Value::Object(new)), Some(Value::Object(old))) = (a.first(), a.get(1)) {
                    let (nid, oid) = (new.borrow().kind, old.borrow().kind);
                    if let (ObjKind::Dom(n), ObjKind::Dom(o)) = (nid, oid) {
                        it.dom.replace_child(id, n, o);
                        it.record_mutation(id, "childList", "", String::new(), String::new(), vec![n], vec![o]);
                        return Ok(Value::Object(old.clone()));
                    }
                }
                Ok(Value::Undefined)
            }))),
            "cloneNode" => Some(Value::Native(Rc::new(move |it, a, _| {
                let deep = a.first().map(truthy).unwrap_or(false);
                let parent = it.dom.nodes[id].parent.unwrap_or(0);
                let copy = it.dom.clone_node(id, parent, deep);
                it.dom.detach(copy);
                Ok(it.dom_value(copy))
            }))),
            "getElementsByTagName" | "getElementsByClassName" => {
                let by_class = key == "getElementsByClassName";
                let tag = key.to_string();
                Some(Value::Native(Rc::new(move |it, a, _| {
                    let needle = a.first().map(to_string).unwrap_or_default();
                    let ids = if by_class { it.dom.get_elements_by_class_name(&needle) } else { it.dom.get_elements_by_tag_name(&needle) };
                    let values = ids.into_iter().filter(|&n| is_descendant(&it.dom, id, n)).map(|n| it.dom_value(n)).collect();
                    let _ = tag;
                    Ok(Value::Object(array_of(values)))
                })))
            }
            "closest" | "matches" => {
                let matches_only = key == "matches";
                Some(Value::Native(Rc::new(move |it, a, _| {
                    let selector = a.first().map(to_string).unwrap_or_default();
                    if matches_only { return Ok(Value::Bool(it.dom.matches(id, &selector))); }
                    Ok(it.dom.closest(id, &selector).map(|n| it.dom_value(n)).unwrap_or(Value::Null))
                })))
            }
            "getContext" => Some(Value::Native(Rc::new(move |it, a, _| {
                let context = a.first().map(to_string).unwrap_or_default();
                if context != "2d" { return Ok(Value::Null); }
                let c = JsObject::new(ObjKind::CanvasCtx(id));
                let push = |name: &str| {
                    let n = name.to_string();
                    Value::Native(Rc::new(move |it, a, _| {
                        let num = |i: usize| a.get(i).map(to_num).unwrap_or(0.0);
                        let cmd = match n.as_str() {
                            "fillRect" => CanvasCommand::FillRect(num(0), num(1), num(2), num(3)),
                            "clearRect" => CanvasCommand::ClearRect(num(0), num(1), num(2), num(3)),
                            "strokeRect" => CanvasCommand::StrokeRect(num(0), num(1), num(2), num(3)),
                            "beginPath" => CanvasCommand::BeginPath,
                            "closePath" => CanvasCommand::ClosePath,
                            "moveTo" => CanvasCommand::MoveTo(num(0), num(1)),
                            "lineTo" => CanvasCommand::LineTo(num(0), num(1)),
                            "arc" => CanvasCommand::Arc(num(0), num(1), num(2), num(3), num(4),
                                a.get(5).map(|v| truthy(v)).unwrap_or(false)),
                            "fill" => CanvasCommand::Fill,
                            "stroke" => CanvasCommand::Stroke,
                            "fillText" => CanvasCommand::FillText(a.first().map(to_string).unwrap_or_default(), num(1), num(2)),
                            "strokeText" => CanvasCommand::StrokeText(a.first().map(to_string).unwrap_or_default(), num(1), num(2)),
                            "save" => CanvasCommand::Save,
                            "restore" => CanvasCommand::Restore,
                            _ => CanvasCommand::BeginPath,
                        };
                        it.canvas_commands.push((id, cmd));
                        Ok(Value::Undefined)
                    }))
                };
                for name in ["fillRect", "clearRect", "strokeRect", "beginPath", "closePath", "moveTo", "lineTo",
                             "arc", "fill", "stroke", "fillText", "strokeText", "save", "restore"] {
                    c.borrow_mut().props.insert(name.into(), push(name));
                }
                // drawing state defaults
                {
                    let mut b = c.borrow_mut();
                    b.props.insert("fillStyle".into(), Value::Str("#000000".into()));
                    b.props.insert("strokeStyle".into(), Value::Str("#000000".into()));
                    b.props.insert("lineWidth".into(), Value::Num(1.0));
                    b.props.insert("globalAlpha".into(), Value::Num(1.0));
                    b.props.insert("font".into(), Value::Str("10px sans-serif".into()));
                }
                c.borrow_mut().props.insert("canvas".into(), it.dom_value(id));
                Ok(Value::Object(c))
            }))),
            "dataset" => {
                let data = self.dom.dataset(id);
                let o = JsObject::new(ObjKind::Plain);
                for (k, v) in data { o.borrow_mut().props.insert(k, Value::Str(v)); }
                Some(Value::Object(o))
            }
            "setAttributeNS" => Some(Value::Native(Rc::new(move |it, a, _| {
                let ns = a.first().map(to_string).unwrap_or_default();
                let name = a.get(1).map(to_string).unwrap_or_default();
                let value = a.get(2).map(to_string).unwrap_or_default();
                it.dom.set_attribute_ns(id, &ns, &name, &value);
                Ok(Value::Undefined)
            }))),
            "dispatchEvent" => Some(Value::Native(Rc::new(move |it, a, _| {
                let event = a.first().cloned().unwrap_or(Value::Undefined);
                it.dispatch_event(id, event).map_err(Value::Str)
            }))),
            "content" => self.dom.template_content(id).map(|n| self.dom_value(n)),
            _ => {
                if let Some(tag) = self.dom.tag(id) {
                    if tag == "input" && key == "value" { return Some(Value::Str(String::new())); }
                }
                None
            }
        }
    }

    fn set_dom_prop(&mut self, id: NodeId, key: &str, value: Value) {
        let v = to_string(&value);
        let old = if matches!(key, "textContent" | "innerText") { self.dom.text_content(id) }
            else { self.dom.attr(id, key).unwrap_or("").to_string() };
        let kind = if matches!(key, "textContent" | "innerText" | "value") { "characterData" } else { "attributes" };
        self.record_mutation(id, kind, key, old, v.clone(), Vec::new(), Vec::new());
        match key {
            "textContent" | "innerText" => self.dom.set_text_content(id, &v),
            "innerHTML" => {
                let children: Vec<NodeId> = self.dom.nodes[id].children.clone();
                for c in children { self.dom.remove(c); }
                parse_fragment(&v, &mut self.dom, id);
            }
            "className" => self.dom.set_attr(id, "class", &v),
            "id" => self.dom.set_attr(id, "id", &v),
            "href" | "src" | "value" | "placeholder" | "type" => self.dom.set_attr(id, key, &v),
            "onclick" => { self.onclick.insert(id, value); }
            _ => { if key.starts_with("data-") { self.dom.set_attr(id, key, &v); } }
        }
    }

    fn style_prop(&self, id: NodeId, key: &str) -> Option<Value> {
        let decls = parse_declarations_public(self.dom.attr(id, "style").unwrap_or(""));
        decls.into_iter().find(|(k, _)| k == key).map(|(_, v)| Value::Str(v))
    }

    fn classlist_prop(&self, id: NodeId, key: &str) -> Option<Value> {
        let classes: Vec<String> = self.dom.attr(id, "class").unwrap_or("").split_whitespace().map(String::from).collect();
        match key {
            "add" | "remove" | "toggle" | "contains" => {
                let k = key.to_string();
                Some(Value::Native(Rc::new(move |it, a, _| {
                    let name = a.first().map(to_string).unwrap_or_default();
                    let mut cls: Vec<String> = it.dom.attr(id, "class").unwrap_or("").split_whitespace().map(String::from).collect();
                    let exists = cls.iter().any(|c| c == &name);
                    match k.as_str() {
                        "add" if !exists => cls.push(name.clone()),
                        "remove" => cls.retain(|c| c != &name),
                        "toggle" => {
                            let force = a.get(1).map(truthy);
                            let add = force.unwrap_or(!exists);
                            if add && !exists { cls.push(name.clone()); }
                            if !add { cls.retain(|c| c != &name); }
                        },
                        _ => {}
                    }
                    it.dom.set_attr(id, "class", &cls.join(" "));
                    Ok(Value::Bool(if k == "contains" { exists } else { !exists }))
                })))
            }
            "length" => Some(Value::Num(classes.len() as f64)),
            _ => None,
        }
    }
}

fn loop_env_define(env: &EnvRef, name: &str, v: Value) { env.borrow_mut().set(name, v); }

fn is_descendant(dom: &Dom, ancestor: NodeId, node: NodeId) -> bool {
    let mut p = dom.nodes[node].parent;
    while let Some(x) = p { if x == ancestor { return true; } p = dom.nodes[x].parent; }
    false
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Num(n) => *n != 0.0 && !n.is_nan(),
        Value::Str(s) => !s.is_empty(),
        _ => true,
    }
}

pub fn to_num(v: &Value) -> f64 {
    match v {
        Value::Num(n) => *n,
        Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Null => 0.0,
        Value::Undefined => f64::NAN,
        Value::Str(s) => s.trim().parse().unwrap_or(f64::NAN),
        Value::Object(_) => f64::NAN,
        _ => f64::NAN,
    }
}

pub fn to_string(v: &Value) -> String {
    match v {
        Value::Undefined => "undefined".into(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => {
            if n.is_nan() { "NaN".into() }
            else if n.is_infinite() { if *n < 0.0 { "-Infinity".into() } else { "Infinity".into() } }
            else if n.fract() == 0.0 { format!("{:.0}", n) }
            else { n.to_string() }
        }
        Value::Str(s) => s.clone(),
        Value::Func(_) | Value::Native(_) => "function".into(),
        Value::Object(o) => {
            let b = o.borrow();
            if let Some(_v) = b.props.get("toString") { return format!("[object Object]"); }
            match b.kind { ObjKind::Array => "[object Array]".into(), _ => "[object Object]".into() }
        }
    }
}

fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => Rc::ptr_eq(x, y),
        (Value::Func(x), Value::Func(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn loose_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Undefined) | (Value::Undefined, Value::Null) => true,
        (Value::Num(_) | Value::Str(_) | Value::Bool(_), Value::Num(_) | Value::Str(_) | Value::Bool(_)) => to_num(a) == to_num(b),
        (Value::Bool(_), _) | (_, Value::Bool(_)) => to_num(a) == to_num(b),
        _ => strict_eq(a, b),
    }
}

fn binary_op(op: &str, l: &Value, r: &Value) -> Result<Value, Value> {
    Ok(match op {
        "+" => match (l, r) {
            (Value::Str(_), _) | (_, Value::Str(_)) => Value::Str(format!("{}{}", to_string(l), to_string(r))),
            _ => Value::Num(to_num(l) + to_num(r)),
        },
        "-" => Value::Num(to_num(l) - to_num(r)),
        "*" => Value::Num(to_num(l) * to_num(r)),
        "/" => Value::Num(to_num(l) / to_num(r)),
        "%" => Value::Num(to_num(l) % to_num(r)),
        "**" => Value::Num(to_num(l).powf(to_num(r))),
        "==" => Value::Bool(loose_eq(l, r)),
        "!=" => Value::Bool(!loose_eq(l, r)),
        "===" => Value::Bool(strict_eq(l, r)),
        "!==" => Value::Bool(!strict_eq(l, r)),
        "<" => Value::Bool(to_num(l) < to_num(r)),
        ">" => Value::Bool(to_num(l) > to_num(r)),
        "<=" => Value::Bool(to_num(l) <= to_num(r)),
        ">=" => Value::Bool(to_num(l) >= to_num(r)),
        "&" => Value::Num((to_num(l) as i64 & to_num(r) as i64) as f64),
        "|" => Value::Num((to_num(l) as i64 | to_num(r) as i64) as f64),
        "^" => Value::Num((to_num(l) as i64 ^ to_num(r) as i64) as f64),
        "<<" => Value::Num(((to_num(l) as i64) << (to_num(r) as u32 & 63)) as f64),
        ">>" => Value::Num((to_num(l) as i64 >> (to_num(r) as u32 & 63)) as f64),
        _ => Value::Undefined,
    })
}

fn json_stringify(v: &Value) -> String {
    match v {
        Value::Undefined | Value::Null | Value::Func(_) | Value::Native(_) => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => if n.is_finite() { n.to_string() } else { "null".into() },
        Value::Str(s) => {
            let mut out = String::from("\"");
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""), '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"), '\r' => out.push_str("\\r"), '\t' => out.push_str("\\t"),
                    _ => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Value::Object(o) => {
            let b = o.borrow();
            if b.kind == ObjKind::Array {
                let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let items: Vec<String> = (0..n).map(|i| json_stringify(b.props.get(&i.to_string()).unwrap_or(&Value::Null))).collect();
                format!("[{}]", items.join(","))
            } else {
                let mut keys: Vec<&String> = b.props.keys().collect();
                keys.sort();
                let items: Vec<String> = keys.iter().map(|k| format!("{}:{}", json_stringify(&Value::Str((*k).clone())), json_stringify(&b.props[*k]))).collect();
                format!("{{{}}}", items.join(","))
            }
        }
    }
}

struct JsonParser<'a> { s: &'a [u8], pos: usize }
impl<'a> JsonParser<'a> {
    fn ws(&mut self) { while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() { self.pos += 1; } }
    fn eat(&mut self, c: u8) -> bool { self.ws(); if self.s.get(self.pos) == Some(&c) { self.pos += 1; true } else { false } }
    fn string(&mut self) -> Option<String> {
        if !self.eat(b'"') { return None; }
        let mut out = String::new();
        while self.pos < self.s.len() {
            let c = self.s[self.pos]; self.pos += 1;
            match c {
                b'"' => return Some(out),
                b'\\' => {
                    let e = *self.s.get(self.pos)?; self.pos += 1;
                    match e { b'n' => out.push('\n'), b'r' => out.push('\r'), b't' => out.push('\t'), b'"' => out.push('"'), b'\\' => out.push('\\'), b'/' => out.push('/'), _ => out.push(e as char) }
                }
                _ => out.push(c as char),
            }
        }
        None
    }
    fn value(&mut self) -> Option<Value> {
        self.ws();
        match *self.s.get(self.pos)? {
            b'"' => Some(Value::Str(self.string()?)),
            b'{' => {
                self.pos += 1;
                let o = JsObject::new(ObjKind::Plain);
                if self.eat(b'}') { return Some(Value::Object(o)); }
                loop {
                    let k = self.string()?;
                    if !self.eat(b':') { return None; }
                    let v = self.value()?;
                    o.borrow_mut().props.insert(k, v);
                    if self.eat(b'}') { break; }
                    if !self.eat(b',') { return None; }
                }
                Some(Value::Object(o))
            }
            b'[' => {
                self.pos += 1;
                let mut vals = Vec::new();
                if self.eat(b']') { return Some(Value::Object(array_of(vals))); }
                loop {
                    vals.push(self.value()?);
                    if self.eat(b']') { break; }
                    if !self.eat(b',') { return None; }
                }
                Some(Value::Object(array_of(vals)))
            }
            b't' => { self.pos += 4; Some(Value::Bool(true)) }
            b'f' => { self.pos += 5; Some(Value::Bool(false)) }
            b'n' => { self.pos += 4; Some(Value::Null) }
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                while self.pos < self.s.len() && matches!(self.s[self.pos], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') { self.pos += 1; }
                Some(Value::Num(String::from_utf8_lossy(&self.s[start..self.pos]).parse().ok()?))
            }
            _ => None,
        }
    }
}
fn xpath_evaluate(it: &mut Interp, context: NodeId, expr: &str) -> Value {
    let expression = expr.trim().trim_start_matches('.').trim_start_matches('/');
    let steps: Vec<&str> = expression.split('/').filter(|s| !s.is_empty()).collect();
    let mut current: Vec<NodeId> = vec![context];
    for step in steps {
        let (selector, attribute) = if let Some(open) = step.find('[') {
            let close = step.find(']').unwrap_or(step.len());
            (&step[..open], Some(&step[open + 1..close]))
        } else { (step, None) };
        let tag = if selector.is_empty() || selector == "*" { "*" } else { selector };
        let mut css = tag.to_string();
        if let Some(predicate) = attribute {
            let predicate = predicate.trim().trim_start_matches('@');
            if let Some((name, value)) = predicate.split_once('=') {
                css.push_str(&format!("[{}='{}']", name.trim(), value.trim().trim_matches(|c| c == '"' || c == '\'')));
            }
        }
        let mut found = Vec::new();
        for node in current {
            if node == context || node == it.dom.root {
                for id in it.dom.query_selector_all(&css) { if !found.contains(&id) { found.push(id); } }
            } else {
                let descendants = it.dom.query_selector_all(&css);
                for id in descendants { if is_descendant(&it.dom, node, id) && !found.contains(&id) { found.push(id); } }
            }
        }
        current = found;
    }
    let values: Vec<Value> = current.into_iter().map(|id| it.dom_value(id)).collect();
    let o = JsObject::new(ObjKind::Plain);
    let shared = Rc::new(RefCell::new(0usize));
    o.borrow_mut().props.insert("snapshotLength".into(), Value::Num(values.len() as f64));
    let snapshot = values.clone();
    o.borrow_mut().props.insert("snapshotItem".into(), Value::Native(Rc::new(move |_, a, _| {
        let i = a.first().map(to_num).unwrap_or(0.0) as usize;
        Ok(snapshot.get(i).cloned().unwrap_or(Value::Null))
    })));
    let cursor = shared.clone();
    let iterator = values.clone();
    o.borrow_mut().props.insert("iterateNext".into(), Value::Native(Rc::new(move |_, _, _| {
        let mut i = cursor.borrow_mut();
        let value = iterator.get(*i).cloned().unwrap_or(Value::Null);
        *i += 1;
        Ok(value)
    })));
    Value::Object(o)
}

fn object_bytes(value: &Value) -> Vec<u8> {
    match value {
        Value::Object(o) => {
            let direct = { o.borrow().props.get("__bytes").cloned() };
            let from_buffer = { o.borrow().props.get("__buffer").cloned() };
            if let Some(Value::Str(s)) = direct { return string_to_bytes(&s); }
            if let Some(Value::Object(buf)) = from_buffer {
                if let Some(Value::Str(s)) = buf.borrow().props.get("__bytes") { return string_to_bytes(s); }
            }
            Vec::new()
        }
        Value::Str(s) => string_to_bytes(s),
        _ => Vec::new(),
    }
}

fn query_pairs(query: &str) -> Vec<(String, String)> {
    query.trim_start_matches('?').split('&').filter(|part| !part.is_empty()).map(|part| {
        let mut split = part.splitn(2, '=');
        let key = split.next().unwrap_or("").replace('+', " ");
        let value = split.next().unwrap_or("").replace('+', " ");
        (key, value)
    }).collect()
}

fn search_params_object(pairs: Vec<(String, String)>) -> Value {
    let o = JsObject::new(ObjKind::Plain);
    o.borrow_mut().props.insert("__pairs".into(), Value::Str(pairs.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")));
    o.borrow_mut().props.insert("get".into(), Value::Native(Rc::new(|_, a, this| {
        let key = a.first().map(to_string).unwrap_or_default();
        let pairs = match &this { Value::Object(o) => match o.borrow().props.get("__pairs") { Some(Value::Str(s)) => query_pairs(s), _ => Vec::new() }, _ => Vec::new() };
        Ok(pairs.into_iter().find(|(k, _)| k == &key).map(|(_, v)| Value::Str(v)).unwrap_or(Value::Null))
    })));
    o.borrow_mut().props.insert("set".into(), Value::Native(Rc::new(|_, a, this| {
        let key = a.first().map(to_string).unwrap_or_default();
        let value = a.get(1).map(to_string).unwrap_or_default();
        let mut pairs = match &this { Value::Object(o) => match o.borrow().props.get("__pairs") { Some(Value::Str(s)) => query_pairs(s), _ => Vec::new() }, _ => Vec::new() };
        if let Some(entry) = pairs.iter_mut().find(|(k, _)| k == &key) { entry.1 = value; }
        else { pairs.push((key, value)); }
        if let Value::Object(o) = &this {
            o.borrow_mut().props.insert("__pairs".into(), Value::Str(pairs.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")));
        }
        Ok(Value::Undefined)
    })));
    o.borrow_mut().props.insert("toString".into(), Value::Native(Rc::new(|_, _, this| {
        let pairs = match &this { Value::Object(o) => match o.borrow().props.get("__pairs") { Some(Value::Str(s)) => query_pairs(s), _ => Vec::new() }, _ => Vec::new() };
        Ok(Value::Str(pairs.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")))
    })));
    Value::Object(o)
}

fn event_target_methods(target: &Value) {
    let Value::Object(o) = target else { return };
    let add = Rc::new(|_: &mut Interp, a: &[Value], this: Value| {
        let event_type = a.first().map(to_string).unwrap_or_default();
        let Some(Value::Func(_) | Value::Native(_)) = a.get(1) else { return Ok(Value::Undefined) };
        let Value::Object(o) = &this else { return Ok(Value::Undefined) };
        let existing = { o.borrow().props.get("__listeners").cloned() };
        let listeners = match existing {
            Some(Value::Object(l)) => l,
            _ => {
                let l = JsObject::new(ObjKind::Plain);
                l.borrow_mut().props.insert("length".into(), Value::Num(0.0));
                o.borrow_mut().props.insert("__listeners".into(), Value::Object(l.clone()));
                l
            }
        };
        let index = to_num(listeners.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
        let entry = JsObject::new(ObjKind::Plain);
        entry.borrow_mut().props.insert("type".into(), Value::Str(event_type));
        entry.borrow_mut().props.insert("fn".into(), a.get(1).cloned().unwrap_or(Value::Undefined));
        listeners.borrow_mut().props.insert(index.to_string(), Value::Object(entry));
        listeners.borrow_mut().props.insert("length".into(), Value::Num((index + 1) as f64));
        Ok(Value::Undefined)
    });
    let remove = Rc::new(|_: &mut Interp, a: &[Value], this: Value| {
        let event_type = a.first().map(to_string).unwrap_or_default();
        let Value::Object(o) = &this else { return Ok(Value::Undefined) };
        let listeners = match o.borrow().props.get("__listeners") { Some(Value::Object(l)) => l.clone(), _ => return Ok(Value::Undefined) };
        let n = to_num(listeners.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
        for i in 0..n {
            let keep = match listeners.borrow().props.get(&i.to_string()) {
                Some(Value::Object(entry)) => match entry.borrow().props.get("type") { Some(Value::Str(t)) => t != &event_type, _ => true },
                _ => true,
            };
            if !keep { listeners.borrow_mut().props.remove(&i.to_string()); }
        }
        Ok(Value::Undefined)
    });
    let dispatch: NativeFn = Rc::new(|it, a, this| {
        let event_type = match a.first() {
            Some(Value::Object(e)) => match e.borrow().props.get("type") { Some(Value::Str(t)) => t.clone(), _ => return Ok(Value::Bool(false)) },
            other => other.map(to_string).unwrap_or_default(),
        };
        let listeners = match &this {
            Value::Object(o) => match o.borrow().props.get("__listeners") { Some(Value::Object(l)) => l.clone(), _ => return Ok(Value::Bool(true)) },
            _ => return Ok(Value::Bool(true)),
        };
        let n = to_num(listeners.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
        for i in 0..n {
            let entry = listeners.borrow().props.get(&i.to_string()).cloned();
            if let Some(Value::Object(entry)) = entry {
                let matches = match entry.borrow().props.get("type") { Some(Value::Str(t)) => t == &event_type, _ => false };
                if !matches { continue; }
                if let Some(f) = entry.borrow().props.get("fn").cloned() {
                    let event = a.first().cloned().unwrap_or_else(|| {
                        let e = JsObject::new(ObjKind::Plain);
                        e.borrow_mut().props.insert("type".into(), Value::Str(event_type.clone()));
                        e.borrow_mut().props.insert("target".into(), this.clone());
                        Value::Object(e)
                    });
                    it.call_value(&f, this.clone(), &[event])?;
                }
            }
        }
        Ok(Value::Bool(true))
    });
    o.borrow_mut().props.insert("addEventListener".into(), Value::Native(add));
    o.borrow_mut().props.insert("removeEventListener".into(), Value::Native(remove));
    o.borrow_mut().props.insert("dispatchEvent".into(), Value::Native(dispatch));
}

fn bytes_to_string(bytes: &[u8]) -> String { bytes.iter().map(|&b| b as char).collect() }
fn string_to_bytes(text: &str) -> Vec<u8> { text.chars().map(|c| c as u8).collect() }

fn element_size(kind: &str) -> usize {
    match kind { "Uint16Array" | "Int16Array" => 2, "Uint32Array" | "Int32Array" | "Float32Array" => 4, "Float64Array" => 8, _ => 1 }
}

fn typed_decode(kind: &str, bytes: &[u8], index: usize) -> f64 {
    let size = element_size(kind);
    let at = index * size;
    if at + size > bytes.len() { return 0.0; }
    let slice = &bytes[at..at + size];
    match kind {
        "Int8Array" => slice[0] as i8 as f64,
        "Uint16Array" => u16::from_le_bytes([slice[0], slice[1]]) as f64,
        "Int16Array" => i16::from_le_bytes([slice[0], slice[1]]) as f64,
        "Uint32Array" => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64,
        "Int32Array" => i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64,
        "Float32Array" => f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64,
        "Float64Array" => f64::from_le_bytes([slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7]]),
        _ => slice[0] as f64,
    }
}

fn typed_encode(kind: &str, bytes: &mut Vec<u8>, index: usize, value: f64) {
    let size = element_size(kind);
    let at = index * size;
    if at + size > bytes.len() { return; }
    let encoded: Vec<u8> = match kind {
        "Int8Array" => vec![value as i8 as u8],
        "Uint16Array" => (value as u16).to_le_bytes().to_vec(),
        "Int16Array" => (value as i16).to_le_bytes().to_vec(),
        "Uint32Array" => (value as u32).to_le_bytes().to_vec(),
        "Int32Array" => (value as i32).to_le_bytes().to_vec(),
        "Float32Array" => (value as f32).to_le_bytes().to_vec(),
        "Float64Array" => value.to_le_bytes().to_vec(),
        _ => vec![value as u8],
    };
    bytes[at..at + size].copy_from_slice(&encoded);
}

fn typed_array(kind: &str, bytes: Vec<u8>) -> Value {
    let size = element_size(kind);
    let count = bytes.len() / size.max(1);
    let buffer = JsObject::new(ObjKind::Plain);
    buffer.borrow_mut().props.insert("__kind".into(), Value::Str("ArrayBuffer".into()));
    buffer.borrow_mut().props.insert("__bytes".into(), Value::Str(bytes_to_string(&bytes)));
    buffer.borrow_mut().props.insert("byteLength".into(), Value::Num(bytes.len() as f64));
    let array = JsObject::new(ObjKind::Plain);
    {
        let mut b = array.borrow_mut();
        b.props.insert("__kind".into(), Value::Str(kind.into()));
        b.props.insert("__buffer".into(), Value::Object(buffer));
        b.props.insert("__offset".into(), Value::Num(0.0));
        b.props.insert("length".into(), Value::Num(count as f64));
    }
    let kind_owned = kind.to_string();
    array.borrow_mut().props.insert("set".into(), Value::Native(Rc::new(move |it, a, this| {
        let offset = a.get(1).map(to_num).unwrap_or(0.0) as usize;
        if let Some(Value::Object(source)) = a.first() {
            let values = it.values(&Value::Object(source.clone()));
            for (i, value) in values.into_iter().enumerate() {
                let index = offset + i;
                if let Value::Object(target) = &this {
                    let bytes = match target.borrow().props.get("__buffer") {
                        Some(Value::Object(buf)) => match buf.borrow().props.get("__bytes") { Some(Value::Str(s)) => Some(s.clone()), _ => None },
                        _ => None,
                    };
                    if let Some(text) = bytes {
                        let mut raw = string_to_bytes(&text);
                        typed_encode(&kind_owned, &mut raw, index, to_num(&value));
                        if let Some(Value::Object(buf)) = target.borrow().props.get("__buffer") {
                            buf.borrow_mut().props.insert("__bytes".into(), Value::Str(bytes_to_string(&raw)));
                        }
                    }
                }
            }
        }
        Ok(Value::Undefined)
    })));
    let kind_owned = kind.to_string();
    array.borrow_mut().props.insert("subarray".into(), Value::Native(Rc::new(move |_, a, this| {
        let start = a.first().map(to_num).unwrap_or(0.0) as usize;
        let total = match &this { Value::Object(o) => to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize, _ => 0 };
        let end = a.get(1).map(to_num).unwrap_or(total as f64) as usize;
        let bytes = match &this {
            Value::Object(o) => match o.borrow().props.get("__buffer") {
                Some(Value::Object(buf)) => match buf.borrow().props.get("__bytes") { Some(Value::Str(s)) => string_to_bytes(s), _ => Vec::new() },
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        let unit = element_size(&kind_owned);
        let from = (start * unit).min(bytes.len());
        let to = (end * unit).min(bytes.len());
        Ok(typed_array(&kind_owned, bytes[from..to].to_vec()))
    })));
    array.borrow_mut().props.insert("Symbol.iterator".into(), Value::Native(Rc::new(|it, _, this| {
        let values = it.values(&this);
        Ok(iterator_object(values))
    })));
    Value::Object(array)
}

fn collection_key(value: &Value) -> String {
    match value {
        Value::Undefined => "u".into(),
        Value::Null => "z".into(),
        Value::Bool(b) => format!("b:{b}"),
        Value::Num(n) => format!("n:{:x}", n.to_bits()),
        Value::Str(s) => format!("s:{s}"),
        Value::Object(o) => format!("o:{:p}", Rc::as_ptr(o) as *const ()),
        Value::Func(f) => format!("f:{:p}", Rc::as_ptr(f) as *const ()),
        Value::Native(n) => format!("c:{:p}", Rc::as_ptr(n) as *const ()),
    }
}

fn collection_parts(target: &Value) -> (Rc<RefCell<JsObject>>, Rc<RefCell<JsObject>>) {
    if let Value::Object(o) = target {
        let (entries, order) = {
            let b = o.borrow();
            (
                match b.props.get("__entries") { Some(Value::Object(e)) => e.clone(), _ => JsObject::new(ObjKind::Plain) },
                match b.props.get("__order") { Some(Value::Object(e)) => e.clone(), _ => JsObject::new(ObjKind::Array) },
            )
        };
        (entries, order)
    } else {
        (JsObject::new(ObjKind::Plain), JsObject::new(ObjKind::Array))
    }
}

fn collection_order(order: &Rc<RefCell<JsObject>>) -> Vec<String> {
    let n = to_num(order.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
    (0..n).filter_map(|i| order.borrow().props.get(&i.to_string()).map(to_string)).collect()
}

fn collection_size(target: &Value) -> usize { collection_parts(target).0.borrow().props.len() }

fn make_collection(kind: &str, initial: Option<Value>) -> Value {
    let o = JsObject::new(ObjKind::Plain);
    let entries = JsObject::new(ObjKind::Plain);
    let order = JsObject::new(ObjKind::Array);
    order.borrow_mut().props.insert("length".into(), Value::Num(0.0));
    {
        let mut b = o.borrow_mut();
        b.props.insert("__kind".into(), Value::Str(kind.into()));
        b.props.insert("__entries".into(), Value::Object(entries.clone()));
        b.props.insert("__order".into(), Value::Object(order.clone()));
    }
    let weak = kind.starts_with("Weak");
    let map_like = kind.ends_with("Map");
    if let Some(Value::Object(source)) = initial {
        let is_array = source.borrow().kind == ObjKind::Array;
        let entries_from_source: Vec<(String, Value)> = {
            let b = source.borrow();
            if is_array {
                let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                (0..n).filter_map(|i| {
                    let item = b.props.get(&i.to_string())?;
                    match item {
                        Value::Object(pair) if pair.borrow().kind == ObjKind::Array => {
                            let k = pair.borrow().props.get("0").cloned()?;
                            let v = pair.borrow().props.get("1").cloned()?;
                            Some((collection_key(&k), v))
                        }
                        _ => Some((collection_key(item), if map_like { Value::Bool(true) } else { item.clone() })),
                    }
                }).collect()
            } else {
                b.props.iter().filter(|(k, _)| !k.starts_with("__"))
                    .map(|(k, v)| (collection_key(&Value::Str(k.clone())), v.clone())).collect()
            }
        };
        for (key, value) in entries_from_source {
            let mut eb = entries.borrow_mut();
            if !eb.props.contains_key(&key) {
                let index = to_num(order.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                order.borrow_mut().props.insert(index.to_string(), Value::Str(key.clone()));
                order.borrow_mut().props.insert("length".into(), Value::Num((index + 1) as f64));
            }
            eb.props.insert(key, value);
        }
    }
    let initial_size = collection_size(&Value::Object(o.clone())) as f64;
    o.borrow_mut().props.insert("size".into(), Value::Num(initial_size));
    let set_value = Rc::new(move |it: &mut Interp, a: &[Value], this: Value| {
        let key = a.first().cloned().unwrap_or(Value::Undefined);
        let k = collection_key(&key);
        let value = if map_like { a.get(1).cloned().unwrap_or(Value::Undefined) } else { key.clone() };
        let (entries, order) = collection_parts(&this);
        let is_new = !entries.borrow().props.contains_key(&k);
        if is_new && !weak {
            let index = to_num(order.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
            order.borrow_mut().props.insert(index.to_string(), Value::Str(k.clone()));
            order.borrow_mut().props.insert("length".into(), Value::Num((index + 1) as f64));
        }
        entries.borrow_mut().props.insert(k.clone(), value);
        if let Value::Object(o) = &this {
            o.borrow_mut().props.insert("size".into(), Value::Num(entries.borrow().props.len() as f64));
        }
        let _ = it;
        Ok(this)
    });
    let get_value: NativeFn = Rc::new(|_, a, this| {
        let key = collection_key(a.first().unwrap_or(&Value::Undefined));
        let (entries, _) = collection_parts(&this);
        Ok(entries.borrow().props.get(&key).cloned().unwrap_or(Value::Undefined))
    });
    let has_value: NativeFn = Rc::new(|_, a, this| {
        let key = collection_key(a.first().unwrap_or(&Value::Undefined));
        let (entries, _) = collection_parts(&this);
        Ok(Value::Bool(entries.borrow().props.contains_key(&key)))
    });
    let delete_value: NativeFn = Rc::new(|_, a, this| {
        let key = collection_key(a.first().unwrap_or(&Value::Undefined));
        let (entries, order) = collection_parts(&this);
        let existed = entries.borrow_mut().props.remove(&key).is_some();
        let kept: Vec<String> = collection_order(&order).into_iter().filter(|item| item != &key).collect();
        order.borrow_mut().props.clear();
        for (i, item) in kept.iter().enumerate() { order.borrow_mut().props.insert(i.to_string(), Value::Str(item.clone())); }
        order.borrow_mut().props.insert("length".into(), Value::Num(kept.len() as f64));
        if let Value::Object(o) = &this {
            o.borrow_mut().props.insert("size".into(), Value::Num(entries.borrow().props.len() as f64));
        }
        Ok(Value::Bool(existed))
    });
    let clear_value: NativeFn = Rc::new(|_, _, this| {
        let (entries, order) = collection_parts(&this);
        entries.borrow_mut().props.clear();
        order.borrow_mut().props.clear();
        order.borrow_mut().props.insert("length".into(), Value::Num(0.0));
        if let Value::Object(o) = &this { o.borrow_mut().props.insert("size".into(), Value::Num(0.0)); }
        Ok(Value::Undefined)
    });
    let for_each: NativeFn = Rc::new(move |it, a, this| {
        let callback = a.first().cloned().unwrap_or(Value::Undefined);
        let (entries, order) = collection_parts(&this);
        for key in collection_order(&order) {
            let value = entries.borrow().props.get(&key).cloned().unwrap_or(Value::Undefined);
            let original = Value::Str(key.strip_prefix("s:").unwrap_or(&key).to_string());
            let args = if map_like { vec![value, original, this.clone()] } else { vec![value.clone(), value, this.clone()] };
            it.call_value(&callback, Value::Undefined, &args)?;
        }
        Ok(Value::Undefined)
    });
    let entries_iter: NativeFn = Rc::new(move |_, _, this| {
        let (entries, order) = collection_parts(&this);
        let values = collection_order(&order).into_iter().map(|key| {
            let value = entries.borrow().props.get(&key).cloned().unwrap_or(Value::Undefined);
            if map_like {
                Value::Object(array_of(vec![Value::Str(key.strip_prefix("s:").unwrap_or(&key).to_string()), value]))
            } else { value }
        }).collect();
        Ok(iterator_object(values))
    });
    let keys_iter: NativeFn = Rc::new(move |_, _, this| {
        let (_, order) = collection_parts(&this);
        Ok(iterator_object(collection_order(&order).into_iter().map(|k| Value::Str(k.strip_prefix("s:").unwrap_or(&k).to_string())).collect()))
    });
    let values_iter: NativeFn = Rc::new(move |_, _, this| {
        let (entries, order) = collection_parts(&this);
        Ok(iterator_object(collection_order(&order).into_iter().map(|k| entries.borrow().props.get(&k).cloned().unwrap_or(Value::Undefined)).collect()))
    });
    {
        let mut b = o.borrow_mut();
        b.props.insert("set".into(), Value::Native(set_value.clone()));
        b.props.insert("add".into(), Value::Native(set_value.clone()));
        b.props.insert("get".into(), Value::Native(get_value));
        b.props.insert("has".into(), Value::Native(has_value));
        b.props.insert("delete".into(), Value::Native(delete_value));
        b.props.insert("clear".into(), Value::Native(clear_value));
        b.props.insert("forEach".into(), Value::Native(for_each));
        b.props.insert("entries".into(), Value::Native(entries_iter.clone()));
        b.props.insert("keys".into(), Value::Native(keys_iter));
        b.props.insert("values".into(), Value::Native(values_iter));
        b.props.insert("Symbol.iterator".into(), Value::Native(entries_iter));
    }
    Value::Object(o)
}

fn iterator_object(values: Vec<Value>) -> Value {
    let o = JsObject::new(ObjKind::Plain);
    let index = Rc::new(RefCell::new(0usize));
    let cursor = index.clone();
    let items = values.clone();
    o.borrow_mut().props.insert("next".into(), Value::Native(Rc::new(move |_, _, _| {
        let mut i = cursor.borrow_mut();
        let entry = JsObject::new(ObjKind::Plain);
        if *i < items.len() {
            entry.borrow_mut().props.insert("value".into(), items[*i].clone());
            entry.borrow_mut().props.insert("done".into(), Value::Bool(false));
            *i += 1;
        } else {
            entry.borrow_mut().props.insert("value".into(), Value::Undefined);
            entry.borrow_mut().props.insert("done".into(), Value::Bool(true));
        }
        Ok(Value::Object(entry))
    })));
    let cursor = index.clone();
    o.borrow_mut().props.insert("__values".into(), Value::Native(Rc::new(move |_, _, _| {
        Ok(Value::Object(array_of(values.clone())))
    })));
    let _ = cursor;
    Value::Object(o)
}

fn promise_of(value: Value) -> Value {
    let o = JsObject::new(ObjKind::Plain);
    o.borrow_mut().props.insert("__value".into(), value);
    o.borrow_mut().props.insert("then".into(), Value::Native(Rc::new(|it, a, this| {
        let value = if let Value::Object(o) = &this {
            o.borrow().props.get("__value").cloned().unwrap_or(Value::Undefined)
        } else { Value::Undefined };
        let result = if let Some(f) = a.first() {
            it.call_value(f, Value::Undefined, &[value])?
        } else { value };
        Ok(promise_of(result))
    })));
    Value::Object(o)
}

fn object_entries(it: &mut Interp, args: &[Value], mode: &str) -> Result<Value, Value> {
    let source = args.first().cloned().unwrap_or(Value::Undefined);
    let entries: Vec<(String, Value)> = match &source {
        Value::Object(o) => {
            let b = o.borrow();
            if b.kind == ObjKind::Array {
                let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                (0..n).map(|i| (i.to_string(), b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined))).collect()
            } else {
                b.props.iter().filter(|(k, _)| !k.starts_with("__"))
                    .map(|(k, v)| (k.clone(), v.clone())).collect()
            }
        }
        Value::Str(s) => s.chars().enumerate().map(|(i, c)| (i.to_string(), Value::Str(c.to_string()))).collect(),
        _ => Vec::new(),
    };
    let make = |k: String, v: Value| -> Value {
        match mode {
            "keys" => Value::Str(k),
            "values" => v,
            _ => Value::Object(array_of(vec![Value::Str(k), v])),
        }
    };
    let mut sorted = entries;
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let _ = it;
    Ok(Value::Object(array_of(sorted.into_iter().map(|(k, v)| make(k, v)).collect())))
}

fn array_of(vals: Vec<Value>) -> Rc<RefCell<JsObject>> {
    let o = JsObject::new(ObjKind::Array);
    for (i, v) in vals.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), v.clone()); }
    o.borrow_mut().props.insert("length".into(), Value::Num(vals.len() as f64));
    o
}

// ---------- RegExp ----------

fn regex_value(pattern: &str, flags: &str) -> Value {
    let o = JsObject::new(ObjKind::Plain);
    {
        let mut b = o.borrow_mut();
        b.props.insert("source".into(), Value::Str(pattern.into()));
        b.props.insert("flags".into(), Value::Str(flags.into()));
        b.props.insert("global".into(), Value::Bool(flags.contains('g')));
        b.props.insert("ignoreCase".into(), Value::Bool(flags.contains('i')));
        b.props.insert("multiline".into(), Value::Bool(flags.contains('m')));
        b.props.insert("lastIndex".into(), Value::Num(0.0));
        b.props.insert("exec".into(), Value::Native(Rc::new(|_, a, this| regex_exec(a, &this))));
        b.props.insert("test".into(), Value::Native(Rc::new(|_, a, this| {
            Ok(Value::Bool(!matches!(regex_exec(a, &this)?, Value::Null)))
        })));
        b.props.insert("toString".into(), Value::Native(Rc::new(|_, _, this| {
            let (src, fl, _, _) = regex_parts(&this).unwrap_or_default();
            Ok(Value::Str(format!("/{src}/{fl}")))
        })));
    }
    Value::Object(o)
}

// (source, flags, global, lastIndex) for a regex object value
fn regex_parts(this: &Value) -> Option<(String, String, bool, f64)> {
    if let Value::Object(o) = this {
        let b = o.borrow();
        if !b.props.contains_key("source") { return None; }
        let src = to_string(b.props.get("source")?);
        let fl = to_string(b.props.get("flags").unwrap_or(&Value::Str(String::new())));
        let li = to_num(b.props.get("lastIndex").unwrap_or(&Value::Num(0.0)));
        let g = fl.contains('g');
        Some((src, fl, g, li))
    } else { None }
}

fn compile_regex(src: &str, fl: &str) -> Option<crate::regex::Regex> {
    crate::regex::Regex::new(src, fl).ok()
}

fn spans_to_chars(text: &str) -> Vec<char> { text.chars().collect() }

// single match → JS array (full match, groups, index, input) or Null
fn regex_exec(a: &[Value], this: &Value) -> Result<Value, Value> {
    let (src, fl, global, li) = match regex_parts(this) { Some(x) => x, None => return Ok(Value::Null) };
    let text = to_string(a.first().unwrap_or(&Value::Undefined));
    let re = match compile_regex(&src, &fl) { Some(r) => r, None => return Ok(Value::Null) };
    let chars = spans_to_chars(&text);
    let start = if global { (li as usize).min(chars.len()) } else { 0 };
    let out = match re.exec(&chars, start) {
        Some(spans) => {
            let vals: Vec<Value> = spans.iter()
                .map(|s| s.map(|(a, b)| Value::Str(chars[a..b].iter().collect::<String>())).unwrap_or(Value::Undefined))
                .collect();
            let idx = spans[0].map(|(a, _)| a).unwrap_or(0);
            let m = array_of(vals);
            m.borrow_mut().props.insert("index".into(), Value::Num(idx as f64));
            m.borrow_mut().props.insert("input".into(), Value::Str(text.clone()));
            if global {
                let end = spans[0].map(|(_, b)| b).unwrap_or(idx);
                if let Value::Object(o) = this { o.borrow_mut().props.insert("lastIndex".into(), Value::Num(end as f64)); }
            }
            Value::Object(m)
        }
        None => {
            if global {
                if let Value::Object(o) = this { o.borrow_mut().props.insert("lastIndex".into(), Value::Num(0.0)); }
            }
            Value::Null
        }
    };
    Ok(out)
}

// all matches: (start, end, group values) in char indices
fn regex_all_matches(re: &crate::regex::Regex, chars: &[char]) -> Vec<(usize, usize, Vec<Option<String>>)> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut guard = 0usize;
    while pos <= chars.len() && guard < 100_000 {
        guard += 1;
        match re.exec(chars, pos) {
            Some(spans) => {
                let (s, e) = spans[0].unwrap_or((pos, pos));
                let groups = spans[1..].iter()
                    .map(|g| g.map(|(a, b)| chars[a..b].iter().collect::<String>()))
                    .collect();
                out.push((s, e, groups));
                pos = if e > s { e } else { e + 1 };
            }
            None => break,
        }
    }
    out
}

// first arg as (source, flags) if it is a regex object
fn regex_arg(a: &[Value]) -> Option<(String, String)> {
    a.first().and_then(regex_parts).map(|(src, fl, _, _)| (src, fl))
}

// expand $& / $1-$9 / $$ in a replacement template
fn expand_replacement(template: &str, full: &str, groups: &[Option<String>]) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && i + 1 < chars.len() {
            match chars[i + 1] {
                '$' => { out.push('$'); i += 2; continue; }
                '&' => { out.push_str(full); i += 2; continue; }
                c @ '1'..='9' => {
                    let n = c as usize - '1' as usize;
                    if let Some(Some(g)) = groups.get(n) { out.push_str(g); }
                    i += 2; continue;
                }
                _ => {}
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn json_parse(s: &str) -> Option<Value> {
    let mut p = JsonParser { s: s.as_bytes(), pos: 0 };
    let v = p.value()?;
    p.ws();
    if p.pos == p.s.len() { Some(v) } else { None }
}

fn string_prop(s: &str, key: &str) -> Option<Value> {
    match key {
        "length" => Some(Value::Num(s.chars().count() as f64)),
        "toUpperCase" => Some(Value::Native(Rc::new(move |_, _, this| Ok(Value::Str(to_string(&this).to_uppercase()))))),
        "toLowerCase" => Some(Value::Native(Rc::new(move |_, _, this| Ok(Value::Str(to_string(&this).to_lowercase()))))),
        "trim" => Some(Value::Native(Rc::new(move |_, _, this| Ok(Value::Str(to_string(&this).trim().into()))))),
        "charAt" => Some(Value::Native(Rc::new(move |_, a, this| {
            let chars: Vec<char> = to_string(&this).chars().collect();
            let i = a.first().map(to_num).unwrap_or(0.0) as usize;
            Ok(Value::Str(chars.get(i).map(|c| c.to_string()).unwrap_or_default()))
        }))),
        "indexOf" => Some(Value::Native(Rc::new(move |_, a, this| {
            let hay = to_string(&this);
            let needle = a.first().map(to_string).unwrap_or_default();
            Ok(Value::Num(hay.find(&needle).map(|i| i as f64).unwrap_or(-1.0)))
        }))),
        "includes" => Some(Value::Native(Rc::new(move |_, a, this| {
            Ok(Value::Bool(to_string(&this).contains(&a.first().map(to_string).unwrap_or_default())))
        }))),
        "slice" | "substring" => Some(Value::Native(Rc::new(move |_, a, this| {
            let chars: Vec<char> = to_string(&this).chars().collect();
            let start = a.first().map(to_num).unwrap_or(0.0) as usize;
            let end = a.get(1).map(to_num).map(|n| n as usize).unwrap_or(chars.len());
            Ok(Value::Str(chars[start.min(chars.len())..end.min(chars.len()).max(start)].iter().collect()))
        }))),
        "split" => Some(Value::Native(Rc::new(move |it, a, this| {
            let text = to_string(&this);
            let o = JsObject::new(ObjKind::Array);
            let owned: Vec<String> = if let Some((src, fl)) = regex_arg(a) {
                let chars = spans_to_chars(&text);
                match compile_regex(&src, &fl) {
                    Some(re) => {
                        let all = regex_all_matches(&re, &chars);
                        let mut parts = Vec::new();
                        let mut last = 0usize;
                        for (ms, me, groups) in &all {
                            parts.push(chars[last..*ms].iter().collect::<String>());
                            for g in groups { parts.push(g.clone().unwrap_or_default()); }
                            last = (*me).min(chars.len());
                        }
                        parts.push(chars[last..].iter().collect::<String>());
                        parts
                    }
                    None => vec![text.clone()],
                }
            } else if let Some(Value::Func(_) | Value::Native(_)) = a.get(1) {
                let sep = a.first().map(to_string).unwrap_or_default();
                let callback = a.get(1).cloned().unwrap_or(Value::Undefined);
                let segments: Vec<&str> = if sep.is_empty() { vec![&text] } else { text.split(&sep).collect() };
                let mut parts = Vec::new();
                let mut at = 0usize;
                for (i, segment) in segments.iter().enumerate() {
                    parts.push((*segment).to_string());
                    if i + 1 == segments.len() { break; }
                    let offset = text[at..].find(&sep).map(|p| at + p).unwrap_or(at);
                    let replacement = to_string(&it.call_value(&callback, Value::Undefined,
                        &[Value::Str(sep.clone()), Value::Num(offset as f64), Value::Str(text.clone())])?);
                    parts.push(replacement);
                    at = offset + sep.len().max(1);
                }
                parts
            } else {
                let sep = a.first().map(to_string).unwrap_or_default();
                if sep.is_empty() { text.chars().map(|c| c.to_string()).collect() }
                else { text.split(&sep).map(str::to_string).collect() }
            };
            for (i, p) in owned.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), Value::Str(p.clone())); }
            o.borrow_mut().props.insert("length".into(), Value::Num(owned.len() as f64));
            Ok(Value::Object(o))
        }))),
        "startsWith" => Some(Value::Native(Rc::new(move |_, a, this| Ok(Value::Bool(to_string(&this).starts_with(&a.first().map(to_string).unwrap_or_default())))))),
        "endsWith" => Some(Value::Native(Rc::new(move |_, a, this| Ok(Value::Bool(to_string(&this).ends_with(&a.first().map(to_string).unwrap_or_default())))))),
        "at" => Some(Value::Native(Rc::new(move |_, a, this| {
            let chars: Vec<char> = to_string(&this).chars().collect();
            let index = a.first().map(to_num).unwrap_or(0.0) as isize;
            let resolved = if index < 0 { chars.len() as isize + index } else { index };
            Ok(chars.get(resolved.max(0) as usize).map(|c| Value::Str(c.to_string())).unwrap_or(Value::Undefined))
        }))),
        "padStart" | "padEnd" => {
            let start = key == "padStart";
            Some(Value::Native(Rc::new(move |_, a, this| {
            let target = a.first().map(to_num).unwrap_or(0.0) as usize;
            let fill = a.get(1).map(to_string).unwrap_or_else(|| " ".into());
            let mut text = to_string(&this);
            while text.chars().count() < target {
                if start { text.insert_str(0, &fill); } else { text.push_str(&fill); }
            }
            Ok(Value::Str(text))
        })))
        }
        "repeat" => Some(Value::Native(Rc::new(move |_, a, this| {
            let count = a.first().map(to_num).unwrap_or(0.0).clamp(0.0, 10000.0) as usize;
            Ok(Value::Str(to_string(&this).repeat(count)))
        }))),
        "replace" => Some(Value::Native(Rc::new(move |it, a, this| {
            let text = to_string(&this);
            if let Some((src, fl)) = regex_arg(a) {
                return regex_replace(it, &text, &src, &fl, a.get(1));
            }
            let from = a.first().map(to_string).unwrap_or_default();
            let to = if let Some(Value::Func(_) | Value::Native(_)) = a.get(1) {
                let callback = a.get(1).cloned().unwrap_or(Value::Undefined);
                let offset = text.find(&from).unwrap_or(0);
                to_string(&it.call_value(&callback, Value::Undefined,
                    &[Value::Str(from.clone()), Value::Num(offset as f64), Value::Str(text.clone())])?)
            } else { a.get(1).map(to_string).unwrap_or_default() };
            Ok(Value::Str(text.replacen(&from, &to, 1)))
        }))),
        "replaceAll" => Some(Value::Native(Rc::new(move |it, a, this| {
            let text = to_string(&this);
            if let Some((src, mut fl)) = regex_arg(a) {
                if !fl.contains('g') { fl.push('g'); }
                return regex_replace(it, &text, &src, &fl, a.get(1));
            }
            let from = a.first().map(to_string).unwrap_or_default();
            let offset = text.find(&from).unwrap_or(0);
            let cb = a.get(1).unwrap().clone();
            let to = match a.get(1) {
                Some(Value::Func(_) | Value::Native(_)) => to_string(&it.call_value(&cb, Value::Undefined,
                    &[Value::Str(from.clone()), Value::Num(offset as f64), Value::Str(text.clone())])?),
                Some(t) => to_string(t),
                None => String::new(),
            };
            Ok(Value::Str(text.replace(&from, &to)))
        }))),
        "match" => Some(Value::Native(Rc::new(move |_, a, this| {
            let text = to_string(&this);
            if let Some((src, fl)) = regex_arg(a) {
                let re = match compile_regex(&src, &fl) { Some(r) => r, None => return Ok(Value::Null) };
                let chars = spans_to_chars(&text);
                if fl.contains('g') {
                    let all = regex_all_matches(&re, &chars);
                    if all.is_empty() { return Ok(Value::Null); }
                    let vals = all.iter().map(|(s, e, _)| Value::Str(chars[*s..*e].iter().collect::<String>())).collect();
                    Ok(Value::Object(array_of(vals)))
                } else {
                    match re.exec(&chars, 0) {
                        Some(spans) => {
                            let vals: Vec<Value> = spans.iter().map(|g| g.map(|(s, e)| Value::Str(chars[s..e].iter().collect::<String>())).unwrap_or(Value::Undefined)).collect();
                            let idx = spans[0].map(|(s, _)| s).unwrap_or(0);
                            let m = array_of(vals);
                            m.borrow_mut().props.insert("index".into(), Value::Num(idx as f64));
                            m.borrow_mut().props.insert("input".into(), Value::Str(text));
                            Ok(Value::Object(m))
                        }
                        None => Ok(Value::Null),
                    }
                }
            } else {
                let needle = a.first().map(to_string).unwrap_or_default();
                match text.find(&needle) {
                    Some(i) => {
                        let m = array_of(vec![Value::Str(needle)]);
                        m.borrow_mut().props.insert("index".into(), Value::Num(i as f64));
                        m.borrow_mut().props.insert("input".into(), Value::Str(text));
                        Ok(Value::Object(m))
                    }
                    None => Ok(Value::Null),
                }
            }
        }))),
        "search" => Some(Value::Native(Rc::new(move |_, a, this| {
            let text = to_string(&this);
            if let Some((src, fl)) = regex_arg(a) {
                let re = match compile_regex(&src, &fl) { Some(r) => r, None => return Ok(Value::Num(-1.0)) };
                let chars = spans_to_chars(&text);
                let at = re.exec(&chars, 0).and_then(|s| s[0].map(|(i, _)| i)).map(|i| i as f64).unwrap_or(-1.0);
                Ok(Value::Num(at))
            } else {
                let needle = a.first().map(to_string).unwrap_or_default();
                Ok(Value::Num(text.find(&needle).map(|i| i as f64).unwrap_or(-1.0)))
            }
        }))),
        _ => None,
    }
}

fn regex_replace(it: &mut Interp, text: &str, src: &str, flags: &str, replacement: Option<&Value>) -> Result<Value, Value> {
    let re = match compile_regex(src, flags) { Some(r) => r, None => return Ok(Value::Str(text.to_string())) };
    let chars = spans_to_chars(text);
    let all = regex_all_matches(&re, &chars);
    let mut out = String::new();
    let mut last = 0usize;
    for (s, e, groups) in all {
        out.extend(chars[last..s.min(chars.len())].iter());
        let full: String = chars[s..e.min(chars.len())].iter().collect();
        let rep = match replacement {
            Some(v @ (Value::Func(_) | Value::Native(_))) => {
                let mut cargs = vec![Value::Str(full.clone())];
                for g in &groups { cargs.push(g.clone().map(Value::Str).unwrap_or(Value::Undefined)); }
                cargs.push(Value::Num(s as f64));
                cargs.push(Value::Str(text.to_string()));
                to_string(&it.call_value(v, Value::Undefined, &cargs)?)
            }
            Some(t) => expand_replacement(&to_string(t), &full, &groups),
            None => String::new(),
        };
        out.push_str(&rep);
        last = e;
    }
    out.extend(chars[last.min(chars.len())..].iter());
    Ok(Value::Str(out))
}

fn math_prop(key: &str) -> Option<NativeFn> {
    Some(match key {
        "floor" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).floor()))),
        "ceil" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).ceil()))),
        "round" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).round()))),
        "abs" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).abs()))),
        "sqrt" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).sqrt()))),
        "pow" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).powf(a.get(1).map(to_num).unwrap_or(0.0))))),
        "max" => Rc::new(|_, a, _| Ok(Value::Num(a.iter().map(to_num).fold(f64::NEG_INFINITY, f64::max)))),
        "min" => Rc::new(|_, a, _| Ok(Value::Num(a.iter().map(to_num).fold(f64::INFINITY, f64::min)))),
        "random" => Rc::new(|it, _, _| {
            it.seed ^= it.seed << 13; it.seed ^= it.seed >> 7; it.seed ^= it.seed << 17;
            Ok(Value::Num((it.seed as f64) / (u64::MAX as f64)))
        }),
        "sign" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).signum()))),
        "trunc" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).trunc()))),
        "cbrt" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).cbrt()))),
        "log2" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).log2()))),
        "log10" => Rc::new(|_, a, _| Ok(Value::Num(a.first().map(to_num).unwrap_or(0.0).log10()))),
        "hypot" => Rc::new(|_, a, _| Ok(Value::Num(a.iter().map(to_num).map(|x| x * x).sum::<f64>().sqrt()))),
        _ => return None,
    })
}

fn array_prop(key: &str) -> Option<NativeFn> {
    let key = key.to_string();
    Some(match key.as_str() {
        "push" => Rc::new(|_, a, this| {
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                for (i, v) in a.iter().enumerate() { o.borrow_mut().props.insert((n + i).to_string(), v.clone()); }
                o.borrow_mut().props.insert("length".into(), Value::Num((n + a.len()) as f64));
                Ok(Value::Num((n + a.len()) as f64))
            } else { Ok(Value::Undefined) }
        }),
        "pop" => Rc::new(|_, _, this| {
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                if n == 0 { return Ok(Value::Undefined); }
                let v = o.borrow().props.get(&(n - 1).to_string()).cloned().unwrap_or(Value::Undefined);
                o.borrow_mut().props.remove(&(n - 1).to_string());
                o.borrow_mut().props.insert("length".into(), Value::Num((n - 1) as f64));
                Ok(v)
            } else { Ok(Value::Undefined) }
        }),
        "join" => Rc::new(|_, a, this| {
            let sep = a.first().map(to_string).unwrap_or_else(|| ",".into());
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let parts: Vec<String> = (0..n).map(|i| to_string(o.borrow().props.get(&i.to_string()).unwrap_or(&Value::Undefined))).collect();
                Ok(Value::Str(parts.join(&sep)))
            } else { Ok(Value::Str(String::new())) }
        }),
        "indexOf" => Rc::new(|_, a, this| {
            let want = a.first().cloned().unwrap_or(Value::Undefined);
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                for i in 0..n {
                    if strict_eq(o.borrow().props.get(&i.to_string()).unwrap_or(&Value::Undefined), &want) { return Ok(Value::Num(i as f64)); }
                }
            }
            Ok(Value::Num(-1.0))
        }),
        "slice" => Rc::new(|_, a, this| {
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let start = a.first().map(to_num).unwrap_or(0.0) as usize;
                let end = a.get(1).map(to_num).map(|x| x as usize).unwrap_or(n);
                let out = JsObject::new(ObjKind::Array);
                for i in start.min(n)..end.min(n) {
                    if let Some(v) = o.borrow().props.get(&i.to_string()) { out.borrow_mut().props.insert((i - start).to_string(), v.clone()); }
                }
                out.borrow_mut().props.insert("length".into(), Value::Num(end.min(n).saturating_sub(start) as f64));
                Ok(Value::Object(out))
            } else { Ok(Value::Undefined) }
        }),
        "reverse" => Rc::new(|_, _, this| {
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let vals: Vec<Value> = (0..n).map(|i| o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined)).collect();
                for (i, v) in vals.into_iter().rev().enumerate() { o.borrow_mut().props.insert(i.to_string(), v); }
                return Ok(Value::Object(o));
            }
            Ok(Value::Undefined)
        }),
        "forEach" | "map" | "filter" | "some" | "every" | "find" => Rc::new(move |it, a, this| {
            let Value::Object(o) = &this else { return Ok(Value::Undefined) };
            let (n, f) = {
                let b = o.borrow();
                let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                (n, a.first().cloned().unwrap_or(Value::Undefined))
            };
            let vals: Vec<Value> = (0..n).map(|i| o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined)).collect();
            let mut mapped = Vec::new();
            for (i, value) in vals.iter().cloned().enumerate() {
                let result = it.call_value(&f, Value::Undefined,
                    &[value.clone(), Value::Num(i as f64), Value::Object(o.clone())])?;
                match key.as_str() {
                    "map" => mapped.push(result),
                    "filter" => { if truthy(&result) { mapped.push(value); } }
                    "some" => { if truthy(&result) { return Ok(Value::Bool(true)); } }
                    "every" => { if !truthy(&result) { return Ok(Value::Bool(false)); } }
                    "find" => { if truthy(&result) { return Ok(value); } }
                    _ => {}
                }
            }
            Ok(match key.as_str() {
                "map" | "filter" => Value::Object(array_of(mapped)),
                "some" => Value::Bool(false),
                "every" => Value::Bool(true),
                _ => Value::Undefined,
            })
        }),
        "reduce" => Rc::new(|it, a, this| {
            let Value::Object(o) = &this else { return Ok(Value::Undefined) };
            let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
            let f = a.first().cloned().unwrap_or(Value::Undefined);
            let (mut acc, start) = if a.len() > 1 {
                (a.get(1).cloned().unwrap_or(Value::Undefined), 0usize)
            } else if n > 0 {
                (o.borrow().props.get("0").cloned().unwrap_or(Value::Undefined), 1usize)
            } else { return Err(Value::Str("reduce of empty array".into())) };
            for i in start..n {
                let value = o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined);
                acc = it.call_value(&f, Value::Undefined,
                    &[acc, value, Value::Num(i as f64), Value::Object(o.clone())])?;
            }
            Ok(acc)
        }),
        "includes" => Rc::new(|_, a, this| {
            let want = a.first().cloned().unwrap_or(Value::Undefined);
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let start = a.get(1).map(to_num).unwrap_or(0.0).max(0.0) as usize;
                for i in start..n {
                    let value = o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined);
                    if strict_eq(&value, &want) { return Ok(Value::Bool(true)); }
                }
            }
            Ok(Value::Bool(false))
        }),
        "at" => Rc::new(|_, a, this| {
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let index = a.first().map(to_num).unwrap_or(0.0) as isize;
                let resolved = if index < 0 { n as isize + index } else { index };
                if resolved >= 0 && (resolved as usize) < n {
                    return Ok(o.borrow().props.get(&(resolved as usize).to_string()).cloned().unwrap_or(Value::Undefined));
                }
            }
            Ok(Value::Undefined)
        }),
        "flat" => Rc::new(|_, a, this| {
            let depth = a.first().map(to_num).unwrap_or(1.0).clamp(0.0, 32.0) as usize;
            fn flatten(value: Value, depth: usize, out: &mut Vec<Value>) {
                if depth > 0 {
                    if let Value::Object(o) = &value {
                        if o.borrow().kind == ObjKind::Array {
                            let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                            for i in 0..n {
                                let child = o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined);
                                flatten(child, depth - 1, out);
                            }
                            return;
                        }
                    }
                }
                out.push(value);
            }
            let mut out = Vec::new();
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                for i in 0..n {
                    let value = o.borrow().props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined);
                    flatten(value, depth, &mut out);
                }
            }
            Ok(Value::Object(array_of(out)))
        }),
        "keys" => Rc::new(|_, _, this| {
            if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                return Ok(Value::Object(array_of((0..n).map(|i| Value::Num(i as f64)).collect())));
            }
            Ok(Value::Object(array_of(Vec::new())))
        }),
        _ => return None,
    })
}
