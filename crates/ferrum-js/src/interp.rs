//! JavaScript interpreter: values, scopes, functions, builtins and DOM bindings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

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
    Document, Window, Console, Math, Location, Event,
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

pub struct Interp {
    pub dom: Dom,
    pub sheets: Vec<Stylesheet>,
    pub global: EnvRef,
    pub listeners: Vec<(NodeId, String, Value)>,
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
            dom, sheets, global: global.clone(), listeners: Vec::new(), pending_navigation: None,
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
                    let map = if session { &mut it.session } else { &mut it.storage };
                    map.insert(key, val);
                    Ok(Value::Undefined)
                });
                let remove = Rc::new(move |it: &mut Interp, a: &[Value], _: Value| {
                    let key = a.first().map(to_string).unwrap_or_default();
                    let map = if session { &mut it.session } else { &mut it.storage };
                    map.remove(&key);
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

    pub fn dispatch(&mut self, id: NodeId, event_type: &str) -> Result<(), String> {
        let handlers: Vec<Value> = self.listeners.iter()
            .filter(|(n, t, _)| *n == id && t == event_type)
            .map(|(_, _, f)| f.clone()).collect();
        let event = JsObject::new(ObjKind::Event);
        event.borrow_mut().props.insert("type".into(), Value::Str(event_type.into()));
        event.borrow_mut().props.insert("target".into(), self.dom_value(id));
        for f in handlers {
            if let Err(v) = self.call_value(&f, Value::Object(event.clone()), &[Value::Object(event.clone())]) {
                return Err(format!("event handler: {}", to_string(&v)));
            }
        }
        let prop = format!("on{event_type}");
        if let Some(f) = self.get_prop(self.dom_value(id), &prop) {
            let _ = self.call_value(&f, Value::Object(event.clone()), &[Value::Object(event.clone())]);
        }
        Ok(())
    }

    pub fn run_timers(&mut self) {
        let timers: Vec<Value> = self.listeners.iter().filter(|(_, t, _)| t == "timer").map(|(_, _, f)| f.clone()).collect();
        self.listeners.retain(|(_, t, _)| t != "timer");
        for f in timers { let _ = self.call_value(&f, Value::Undefined, &[]); }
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

    fn exec(&mut self, stmt: &Stmt, env: EnvRef, this: Value) -> Flow {
        match stmt {
            Stmt::Empty => Flow::Normal,
            Stmt::Expr(e) => match self.eval(e, env, this) { Ok(_) => Flow::Normal, Err(v) => Flow::Throw(v) },
            Stmt::Var { kind: _, name, init } => {
                let v = match init { Some(e) => match self.eval(e, env.clone(), this) { Ok(v) => v, Err(v) => return Flow::Throw(v) }, None => Value::Undefined };
                env.borrow_mut().define(name, v);
                Flow::Normal
            }
            Stmt::Function { name, params, body } => {
                let f = Value::Func(Rc::new(Function { name: Some(name.clone()), params: params.clone(), body: body.clone(), env: env.clone() }));
                env.borrow_mut().define(name, f);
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

    fn values(&self, obj: &Value) -> Vec<Value> {
        match obj {
            Value::Object(o) => {
                let b = o.borrow();
                match b.kind {
                    ObjKind::Array => {
                        let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                        (0..n).map(|i| b.props.get(&i.to_string()).cloned().unwrap_or(Value::Undefined)).collect()
                    }
                    _ => b.props.values().cloned().collect(),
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
            Expr::Bool(v) => Ok(Value::Bool(*v)),
            Expr::Null => Ok(Value::Null),
            Expr::This => Ok(this),
            Expr::Ident(name) => Ok(env.borrow().get(name).unwrap_or_else(|| self.get_prop(this.clone(), name).unwrap_or(Value::Undefined))),
            Expr::Array(items) => {
                let o = JsObject::new(ObjKind::Array);
                for (i, e) in items.iter().enumerate() {
                    let v = self.eval(e, env.clone(), this.clone())?;
                    o.borrow_mut().props.insert(i.to_string(), v);
                }
                o.borrow_mut().props.insert("length".into(), Value::Num(items.len() as f64));
                Ok(Value::Object(o))
            }
            Expr::Object(props) => {
                let o = JsObject::new(ObjKind::Plain);
                for (k, e) in props {
                    let v = self.eval(e, env.clone(), this.clone())?;
                    o.borrow_mut().props.insert(k.clone(), v);
                }
                Ok(Value::Object(o))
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
                self.get_prop(o, prop).ok_or_else(|| Value::Str(format!("undefined property {prop}")))
            }
            Expr::Index { obj, index } => {
                let o = self.eval(obj, env.clone(), this.clone())?;
                let k = to_string(&self.eval(index, env, this)?);
                self.get_prop(o, &k).ok_or_else(|| Value::Str(format!("undefined property {k}")))
            }
            Expr::Call { callee, args } => {
                let f = self.eval(callee, env.clone(), this.clone())?;
                let mut vals = Vec::new();
                for a in args { vals.push(self.eval(a, env.clone(), this.clone())?); }
                // Method calls need their object as `this`.
                let recv = match &**callee {
                    Expr::Member { obj, .. } | Expr::Index { obj, .. } => self.eval(obj, env, this.clone())?,
                    _ => Value::Undefined,
                };
                self.call_value(&f, recv, &vals)
            }
            Expr::New { callee, args } => {
                let f = self.eval(callee, env.clone(), this.clone())?;
                let mut vals = Vec::new();
                for a in args { vals.push(self.eval(a, env.clone(), this.clone())?); }
                match &f {
                    Value::Func(_fun) => {
                        let obj = Value::Object(JsObject::new(ObjKind::Plain));
                        self.call_value(&f, obj.clone(), &vals)?;
                        Ok(obj)
                    }
                    Value::Native(n) => n(self, &vals, Value::Undefined),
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

    pub fn call_value(&mut self, f: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        match f {
            Value::Func(fun) => {
                let local = Env::new(Some(fun.env.clone()));
                for (i, p) in fun.params.iter().enumerate() {
                    local.borrow_mut().define(p, args.get(i).cloned().unwrap_or(Value::Undefined));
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

    fn get_prop(&mut self, v: Value, key: &str) -> Option<Value> {
        match &v {
            Value::Str(s) => return string_prop(s, key),
            Value::Num(_) | Value::Bool(_) => return None,
            Value::Object(o) => {
                let b = o.borrow();
                match b.kind {
                    ObjKind::Dom(id) => return self.dom_prop(id, key),
                    ObjKind::Style(id) => return self.style_prop(id, key),
                    ObjKind::ClassList(id) => return self.classlist_prop(id, key),
                    ObjKind::Document => return self.document_prop(key),
                    ObjKind::Window => {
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
                    ObjKind::Event => return b.props.get(key).cloned(),
                    ObjKind::Array => {
                        if let Some(p) = b.props.get(key) { return Some(p.clone()); }
                        if let Some(f) = array_prop(key) { return Some(Value::Native(f)); }
                    }
                    ObjKind::Plain => {
                        if let Some(p) = b.props.get(key) { return Some(p.clone()); }
                    }
                }
            }
            Value::Native(_) => {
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
                let parent = it.dom.document_element().unwrap_or(0);
                let id = it.dom.add(ferrum_html::NodeKind::Element { tag, attrs: Vec::new() }, parent);
                Ok(it.dom_value(id))
            }))),
            "createTextNode" => Some(Value::Native(Rc::new(|it, a, _| {
                let text = a.first().map(to_string).unwrap_or_default();
                let parent = it.dom.document_element().unwrap_or(0);
                let id = it.dom.add(ferrum_html::NodeKind::Text(text), parent);
                Ok(it.dom_value(id))
            }))),
            "addEventListener" => Some(Value::Native(Rc::new(|it, a, _| {
                if let (Some(t), Some(Value::Func(f))) = (a.first(), a.get(1)) {
                    it.listeners.push((usize::MAX, to_string(t), Value::Func(f.clone())));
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
            "nodeName" => Some(Value::Str(self.dom.tag(id).unwrap_or("#text").to_ascii_uppercase())),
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
                    return Ok(Value::Object(child.clone()));
                }
                Ok(Value::Undefined)
            }))),
            "removeChild" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let Some(Value::Object(child)) = a.first() {
                    if let ObjKind::Dom(c) = child.borrow().kind { it.dom.remove(c); }
                }
                Ok(Value::Undefined)
            }))),
            "remove" => Some(Value::Native(Rc::new(move |it, _, _| { it.dom.remove(id); Ok(Value::Undefined) }))),
            "setAttribute" => Some(Value::Native(Rc::new(move |it, a, _| {
                let k = a.first().map(to_string).unwrap_or_default();
                let v = a.get(1).map(to_string).unwrap_or_default();
                it.dom.set_attr(id, &k, &v);
                Ok(Value::Undefined)
            }))),
            "getAttribute" => Some(Value::Native(Rc::new(move |it, a, _| {
                let k = a.first().map(to_string).unwrap_or_default();
                Ok(it.dom.attr(id, &k).map(|v| Value::Str(v.to_string())).unwrap_or(Value::Null))
            }))),
            "addEventListener" => Some(Value::Native(Rc::new(move |it, a, _| {
                if let (Some(t), Some(Value::Func(f))) = (a.first(), a.get(1)) {
                    it.listeners.push((id, to_string(t), Value::Func(f.clone())));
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
                        "toggle" => if exists { cls.retain(|c| c != &name) } else { cls.push(name.clone()) },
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
fn array_of(vals: Vec<Value>) -> Rc<RefCell<JsObject>> {
    let o = JsObject::new(ObjKind::Array);
    for (i, v) in vals.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), v.clone()); }
    o.borrow_mut().props.insert("length".into(), Value::Num(vals.len() as f64));
    o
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
        "split" => Some(Value::Native(Rc::new(move |_, a, this| {
            let sep = a.first().map(to_string).unwrap_or_default();
            let o = JsObject::new(ObjKind::Array);
            let text = to_string(&this);
            let owned: Vec<String> = if sep.is_empty() { text.chars().map(|c| c.to_string()).collect() } else { text.split(&sep).map(str::to_string).collect() };
            for (i, p) in owned.iter().enumerate() { o.borrow_mut().props.insert(i.to_string(), Value::Str(p.clone())); }
            o.borrow_mut().props.insert("length".into(), Value::Num(owned.len() as f64));
            Ok(Value::Object(o))
        }))),
        "startsWith" => Some(Value::Native(Rc::new(move |_, a, this| Ok(Value::Bool(to_string(&this).starts_with(&a.first().map(to_string).unwrap_or_default())))))),
        "endsWith" => Some(Value::Native(Rc::new(move |_, a, this| Ok(Value::Bool(to_string(&this).ends_with(&a.first().map(to_string).unwrap_or_default())))))),
        "replace" => Some(Value::Native(Rc::new(move |_, a, this| {
            let from = a.first().map(to_string).unwrap_or_default();
            let to = a.get(1).map(to_string).unwrap_or_default();
            Ok(Value::Str(to_string(&this).replacen(&from, &to, 1)))
        }))),
        _ => None,
    }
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
        _ => return None,
    })
}

fn array_prop(key: &str) -> Option<NativeFn> {
    Some(match key {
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
        "forEach" | "map" => Rc::new(|_, a, this| {
            let map = if let Value::Object(o) = this {
                let n = to_num(o.borrow().props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
                let f = a.first().cloned().unwrap_or(Value::Undefined);
                Some((n, f))
            } else { None };
            let _ = map;
            Ok(Value::Undefined)
        }),
        _ => return None,
    })
}
