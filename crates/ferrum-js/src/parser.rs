//! Recursive-descent + Pratt expression parser for the JavaScript subset.

use crate::ast::*;
use crate::lexer::{Kind, Token, lex};

pub struct Parser { toks: Vec<Token>, pos: usize }

type PResult<T> = Result<T, String>;

pub fn parse(src: &str) -> PResult<Vec<Stmt>> {
    let mut p = Parser { toks: lex(src), pos: 0 };
    p.program()
}

pub fn parse_expression(src: &str) -> PResult<Expr> {
    let mut p = Parser { toks: lex(src), pos: 0 };
    let expression = p.expr(0)?;
    if p.cur().kind != Kind::Eof { return Err(format!("unexpected token {:?}", p.cur().text)); }
    Ok(expression)
}

impl Parser {
    fn cur(&self) -> &Token { &self.toks[self.pos] }
    fn kind_ok(t: &Token, s: &str) -> bool {
        let keyword = s.chars().next().map(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$').unwrap_or(false);
        if keyword { t.kind == Kind::Ident } else { t.kind == Kind::Punct }
    }
    fn is(&self, s: &str) -> bool { self.cur().is(s) && Self::kind_ok(self.cur(), s) }
    fn eat(&mut self, s: &str) -> bool { if self.is(s) { self.pos += 1; true } else { false } }
    fn expect(&mut self, s: &str) -> PResult<()> {
        if self.eat(s) { Ok(()) } else { Err(format!("expected {s}, got {:?}", self.cur().text)) }
    }
    fn ident(&mut self) -> PResult<String> {
        if self.cur().kind == Kind::Ident {
            let s = self.cur().text.clone(); self.pos += 1; Ok(s)
        } else { Err(format!("expected identifier, got {:?}", self.cur().text)) }
    }
    fn program(&mut self) -> PResult<Vec<Stmt>> {
        let mut out = Vec::new();
        while self.cur().kind != Kind::Eof { out.push(self.statement()?); }
        Ok(out)
    }
    fn statement(&mut self) -> PResult<Stmt> {
        let mut decorators = Vec::new();
        while self.is("@") { self.pos += 1; decorators.push(self.ident()?); }
        let mut stmt = self.statement_body()?;
        if !decorators.is_empty() {
            if let Stmt::Class { decorators: ref mut d, .. } = stmt { *d = decorators; }
        }
        Ok(stmt)
    }
    fn statement_body(&mut self) -> PResult<Stmt> {
        if self.eat(";") { return Ok(Stmt::Empty); }
        if self.is("{") { return Ok(Stmt::Block(self.block()?)); }
        if matches!(self.cur().kind, Kind::Str | Kind::Num | Kind::BigInt | Kind::Template | Kind::Regex) {
            let e = self.expr(0)?; self.eat(";"); return Ok(Stmt::Expr(e));
        }
        match self.cur().text.as_str() {
            "var" | "let" | "const" => {
                let kind = self.cur().text.clone(); self.pos += 1;
                self.var_decl(&kind, true)
            }
            "async" if matches!(self.toks.get(self.pos + 1).map(|t| t.text.as_str()), Some("function")) => {
                self.pos += 1;
                self.statement()
            }
            "function" => {
                self.pos += 1;
                let generator = self.eat("*");
                let name = self.ident()?;
                let (params, body) = self.function_tail()?;
                if generator { Ok(Stmt::GeneratorFunction { name, params, body }) }
                else { Ok(Stmt::Function { name, params, body }) }
            }
            "class" => self.class_stmt(),
            "import" if !matches!(self.toks.get(self.pos + 1).map(|t| t.text.as_str()), Some("(")) => self.import_stmt(),
            "export" => self.export_stmt(),
            "switch" => self.switch_stmt(),
            "if" => {
                self.pos += 1;
                self.expect("(")?;
                let cond = self.expr(0)?;
                self.expect(")")?;
                let then = Box::new(self.statement()?);
                let otherwise = if self.eat("else") { Some(Box::new(self.statement()?)) } else { None };
                Ok(Stmt::If { cond, then, otherwise })
            }
            "while" => {
                self.pos += 1; self.expect("(")?;
                let cond = self.expr(0)?; self.expect(")")?;
                Ok(Stmt::While { cond, body: Box::new(self.statement()?) })
            }
            "do" => {
                self.pos += 1;
                let body = Box::new(self.statement()?);
                self.expect("while")?; self.expect("(")?;
                let cond = self.expr(0)?; self.expect(")")?; self.eat(";");
                Ok(Stmt::DoWhile { body, cond })
            }
            "for" => self.for_stmt(),
            "return" => {
                self.pos += 1;
                let v = if self.is(";") || self.is("}") { None } else { Some(self.expr(0)?) };
                self.eat(";");
                Ok(Stmt::Return(v))
            }
            "break" => { self.pos += 1; self.eat(";"); Ok(Stmt::Break) }
            "continue" => { self.pos += 1; self.eat(";"); Ok(Stmt::Continue) }
            "throw" => {
                self.pos += 1; let e = self.expr(0)?; self.eat(";"); Ok(Stmt::Throw(e))
            }
            "try" => {
                self.pos += 1;
                let body = self.block()?;
                let catch = if self.eat("catch") {
                    let name = if self.eat("(") { let n = self.ident()?; self.expect(")")?; n } else { "e".into() };
                    Some((name, self.block()?))
                } else { None };
                let finally = if self.eat("finally") { self.block()? } else { Vec::new() };
                Ok(Stmt::Try { body, catch, finally })
            }
            _ => {
                let e = self.expr(0)?;
                self.eat(";");
                Ok(Stmt::Expr(e))
            }
        }
    }
    fn block(&mut self) -> PResult<Vec<Stmt>> {
        self.expect("{")?;
        let mut out = Vec::new();
        while !self.is("}") && self.cur().kind != Kind::Eof { out.push(self.statement()?); }
        self.expect("}")?;
        Ok(out)
    }
    fn var_decl(&mut self, kind: &str, semicolon: bool) -> PResult<Stmt> {
        let mut declarations = Vec::new();
        loop {
            let pattern = self.pattern()?;
            let init = if self.eat("=") { Some(self.expr(1)?) } else { None };
            declarations.push(Stmt::VarPat { kind: kind.to_string(), pattern, init });
            if !self.eat(",") { break; }
        }
        if semicolon { self.eat(";"); }
        if declarations.len() == 1 { Ok(declarations.remove(0)) } else { Ok(Stmt::Block(declarations)) }
    }
    fn pattern(&mut self) -> PResult<Pat> {
        if self.eat("...") { return Ok(Pat::Rest(Box::new(self.pattern()?))); }
        if self.is("[") {
            self.pos += 1;
            let mut items = Vec::new();
            while !self.is("]") && self.cur().kind != Kind::Eof {
                if self.is(",") {
                    items.push((Pat::Ident("_".into()), None));
                    self.pos += 1;
                    continue;
                }
                let pattern = self.pattern()?;
                let default = if self.eat("=") { Some(self.expr(1)?) } else { None };
                items.push((pattern, default));
                if !self.eat(",") { break; }
            }
            self.expect("]")?;
            return Ok(Pat::Array(items));
        }
        if self.is("{") {
            self.pos += 1;
            let mut items = Vec::new();
            while !self.is("}") && self.cur().kind != Kind::Eof {
                if self.eat("...") {
                    items.push(("...".into(), Pat::Rest(Box::new(Pat::Ident(self.ident()?))), None));
                } else {
                    let key = self.ident()?;
                    let (name, default) = if self.eat(":") {
                        let pattern = self.pattern()?;
                        let default = if self.eat("=") { Some(self.expr(1)?) } else { None };
                        (pattern, default)
                    } else {
                        let default = if self.eat("=") { Some(self.expr(1)?) } else { None };
                        (Pat::Ident(key.clone()), default)
                    };
                    items.push((key, name, default));
                }
                if !self.eat(",") { break; }
            }
            self.expect("}")?;
            return Ok(Pat::Object(items));
        }
        Ok(Pat::Ident(self.ident()?))
    }
    fn function_tail(&mut self) -> PResult<(Vec<String>, Vec<Stmt>)> {
        self.expect("(")?;
        let mut params = Vec::new();
        if !self.is(")") {
            loop {
                if self.eat("...") { params.push(format!("...{}", self.ident()?)); }
                else { params.push(self.ident()?); }
                if !self.eat(",") { break; }
            }
        }
        self.expect(")")?;
        Ok((params, self.block()?))
    }
    fn for_stmt(&mut self) -> PResult<Stmt> {
        self.expect("for")?; self.expect("(")?;
        let init = if self.is(";") { None } else if matches!(self.cur().text.as_str(), "var" | "let" | "const") {
            let kind = self.cur().text.clone(); self.pos += 1;
            let name = self.ident()?;
            if self.eat("in") {
                let iterable = self.expr(0)?;
                self.expect(")")?;
                let body = Box::new(self.statement()?);
                return Ok(Stmt::ForIn { name, iterable, body });
            }
            if self.eat("of") {
                let iterable = self.expr(0)?;
                self.expect(")")?;
                let body = Box::new(self.statement()?);
                return Ok(Stmt::ForOf { name, iterable, body });
            }
            let init_val = if self.eat("=") { Some(self.expr(0)?) } else { None };
            self.eat(";");
            Some(Box::new(Stmt::Var { kind, name, init: init_val }))
        } else {
            let e = self.expr(0)?; self.eat(";"); Some(Box::new(Stmt::Expr(e)))
        };
        let cond = if self.is(";") { None } else { Some(self.expr(0)?) };
        self.expect(";")?;
        let update = if self.is(")") { None } else { Some(self.expr(0)?) };
        self.expect(")")?;
        Ok(Stmt::For { init, cond, update, body: Box::new(self.statement()?) })
    }

    fn expr(&mut self, min_prec: u8) -> PResult<Expr> {
        let mut left = self.unary()?;
        loop {
            if self.cur().kind != Kind::Punct { break; }
            let (op, prec, right_assoc) = match self.cur().text.as_str() {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "??=" | "||=" | "&&=" => (self.cur().text.clone(), 1, true),
                "?" => ("?".into(), 2, true),
                "??" => ("??".into(), 3, false),
                "||" => ("||".into(), 4, false),
                "&&" => ("&&".into(), 5, false),
                "|" => ("|".into(), 6, false),
                "^" => ("^".into(), 7, false),
                "&" => ("&".into(), 8, false),
                "==" | "!=" | "===" | "!==" => (self.cur().text.clone(), 9, false),
                "<" | ">" | "<=" | ">=" => (self.cur().text.clone(), 10, false),
                "<<" | ">>" | ">>>" => (self.cur().text.clone(), 11, false),
                "+" | "-" => (self.cur().text.clone(), 12, false),
                "*" | "/" | "%" => (self.cur().text.clone(), 13, false),
                "**" => ("**".into(), 14, true),
                "," => (",".into(), 0, false),
                _ => break,
            };
            if prec < min_prec { break; }
            self.pos += 1;
            if op == "?" {
                let then = self.expr(0)?;
                self.expect(":")?;
                let otherwise = self.expr(2)?;
                left = Expr::Conditional { cond: Box::new(left), then: Box::new(then), otherwise: Box::new(otherwise) };
                continue;
            }
            let next_min = if right_assoc { prec } else { prec + 1 };
            let right = self.expr(next_min)?;
            if op == "**" {
                if let Expr::Unary { op: unary_op, expr: inner } = left.clone() {
                    if unary_op == "-" || unary_op == "+" {
                        left = Expr::Unary { op: unary_op, expr: Box::new(Expr::Binary {
                            op: "**".into(), left: inner, right: Box::new(right),
                        }) };
                        continue;
                    }
                }
            }
            left = match op.as_str() {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "??=" | "||=" | "&&=" => Expr::Assign { op, left: Box::new(left), right: Box::new(right) },
                "&&" | "||" | "??" => Expr::Logical { op, left: Box::new(left), right: Box::new(right) },
                "," => match left { Expr::Sequence(mut v) => { v.push(right); Expr::Sequence(v) }, _ => Expr::Sequence(vec![left, right]) },
                _ => Expr::Binary { op, left: Box::new(left), right: Box::new(right) },
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> PResult<Expr> {
        if (self.cur().kind == Kind::Punct && matches!(self.cur().text.as_str(), "!" | "-" | "+" | "~"))
            || (self.cur().kind == Kind::Ident && matches!(self.cur().text.as_str(), "typeof" | "void" | "delete" | "await")) {
            let op = self.cur().text.clone(); self.pos += 1;
            return Ok(Expr::Unary { op, expr: Box::new(self.unary()?) });
        }
        if self.is("++") || self.is("--") {
            let op = self.cur().text.clone(); self.pos += 1;
            return Ok(Expr::Update { op, expr: Box::new(self.unary()?), prefix: true });
        }
        if self.eat("yield") {
            let value = if self.is(";") || self.is(")") || self.is("}") || self.is(",") || self.cur().kind == Kind::Eof {
                None
            } else { Some(Box::new(self.expr(1)?)) };
            return Ok(Expr::Yield(value));
        }
        if self.eat("new") {
            let callee = self.new_target()?;
            let args = if self.is("(") { self.args()? } else { Vec::new() };
            let mut e = Expr::New { callee: Box::new(callee), args };
            loop {
                if self.eat(".") {
                    e = Expr::Member { obj: Box::new(e), prop: self.ident()?, computed: false };
                } else if self.eat("[") {
                    let p = self.expr(0)?; self.expect("]")?;
                    e = Expr::Member { obj: Box::new(e), prop: String::new(), computed: true }.with_computed(p)?;
                } else if self.is("(") {
                    e = Expr::Call { callee: Box::new(e), args: self.args()? };
                } else { break; }
            }
            return Ok(e);
        }
        self.postfix()
    }

    fn new_target(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        loop {
            if self.eat(".") {
                let prop = if self.eat("#") { format!("#{}", self.ident()?) } else { self.ident()? };
                e = Expr::Member { obj: Box::new(e), prop, computed: false };
            } else if self.eat("#") {
                e = Expr::Member { obj: Box::new(e), prop: format!("#{}", self.ident()?), computed: false };
            } else if self.eat("[") {
                let p = self.expr(0)?; self.expect("]")?;
                e = Expr::Member { obj: Box::new(e), prop: String::new(), computed: true }.with_computed(p)?;
            } else { break; }
        }
        Ok(e)
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        loop {
            if self.eat("?.") {
                if self.eat("(") {
                    let args = self.args_after_open()?;
                    e = Expr::OptionalCall { callee: Box::new(e), args };
                } else if self.eat("[") {
                    let index = self.expr(0)?;
                    self.expect("]")?;
                    e = Expr::OptionalIndex { obj: Box::new(e), index: Box::new(index) };
                } else {
                    e = Expr::OptionalMember { obj: Box::new(e), prop: self.ident()?, computed: false };
                }
                continue;
            }
            if self.eat(".") {
                let prop = if self.eat("#") { format!("#{}", self.ident()?) } else { self.ident()? };
                e = Expr::Member { obj: Box::new(e), prop, computed: false };
            } else if self.eat("#") {
                e = Expr::Member { obj: Box::new(e), prop: format!("#{}", self.ident()?), computed: false };
            } else if self.eat("[") {
                let p = self.expr(0)?; self.expect("]")?;
                e = Expr::Member { obj: Box::new(e), prop: String::new(), computed: true }.with_computed(p)?;
            } else if self.is("(") {
                e = Expr::Call { callee: Box::new(e), args: self.args()? };
            } else if self.is("++") || self.is("--") {
                let op = self.cur().text.clone(); self.pos += 1;
                e = Expr::Update { op, expr: Box::new(e), prefix: false };
            } else { break; }
        }
        Ok(e)
    }

    fn args(&mut self) -> PResult<Vec<Expr>> {
        self.expect("(")?;
        self.args_after_open()
    }
    fn args_after_open(&mut self) -> PResult<Vec<Expr>> {
        let mut out = Vec::new();
        if !self.is(")") {
            loop {
                if self.eat("...") { out.push(Expr::Spread(Box::new(self.expr(1)?))); }
                else { out.push(self.expr(1)?); }
                if !self.eat(",") { break; }
            }
        }
        self.expect(")")?;
        Ok(out)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let t = self.cur().clone();
        match t.kind {
            Kind::Num => { self.pos += 1; Ok(Expr::Num(t.num)) }
            Kind::BigInt => {
                self.pos += 1;
                let raw = t.text.trim_end_matches('n');
                let value = if raw.starts_with("0x") || raw.starts_with("0X") {
                    i128::from_str_radix(&raw[2..], 16).unwrap_or(0)
                } else { raw.parse().unwrap_or(0) };
                Ok(Expr::BigInt(value))
            }
            Kind::Str => { self.pos += 1; Ok(Expr::Str(t.text)) }
            Kind::Regex => { self.pos += 1; Ok(Expr::RegexLit(t.text, t.flags.clone())) }
            Kind::Template => { self.pos += 1; parse_template(&t.text) }
            Kind::Ident => {
                if t.text == "true" { self.pos += 1; return Ok(Expr::Bool(true)); }
                if t.text == "false" { self.pos += 1; return Ok(Expr::Bool(false)); }
                if t.text == "null" { self.pos += 1; return Ok(Expr::Null); }
                if t.text == "this" { self.pos += 1; return Ok(Expr::This); }
                if t.text == "import" && matches!(self.toks.get(self.pos + 1).map(|t| t.text.as_str()), Some("(")) {
                    self.pos += 1;
                    let args = self.args()?;
                    let spec = match args.first() { Some(Expr::Str(s)) => s.clone(), Some(e) => format!("{e:?}"), None => String::new() };
                    return Ok(Expr::Import(spec));
                }
                if t.text == "function" {
                    self.pos += 1;
                    let generator = self.eat("*");
                    let name = if self.cur().kind == Kind::Ident { Some(self.ident()?) } else { None };
                    let (params, body) = self.function_tail()?;
                    return if generator { Ok(Expr::Generator { name, params, body }) }
                        else { Ok(Expr::Function { name, params, body }) };
                }
                if t.text == "async" && matches!(self.toks.get(self.pos + 1).map(|x| x.text.as_str()), Some("function")) {
                    self.pos += 1;
                    return self.primary();
                }
                self.pos += 1;
                if self.is("=>") {
                    self.pos += 1;
                    let body = if self.is("{") { ArrowBody::Block(self.block()?) } else { ArrowBody::Expr(Box::new(self.expr(1)?)) };
                    return Ok(Expr::Arrow { params: vec![t.text], body });
                }
                Ok(Expr::Ident(t.text))
            }
            Kind::Punct => match t.text.as_str() {
                "(" => {
                    self.pos += 1;
                    let mut items = Vec::new();
                    if !self.is(")") {
                        loop {
                            items.push(self.expr(1)?);
                            if !self.eat(",") { break; }
                        }
                    }
                    self.expect(")")?;
                    if self.eat("=>") {
                        let params = items.iter().map(|e| match e {
                            Expr::Ident(s) => s.clone(),
                            _ => "_".into(),
                        }).collect();
                        let body = if self.is("{") { ArrowBody::Block(self.block()?) } else { ArrowBody::Expr(Box::new(self.expr(1)?)) };
                        return Ok(Expr::Arrow { params, body });
                    }
                    if items.len() == 1 { Ok(items.remove(0)) } else { Ok(Expr::Sequence(items)) }
                }
                "[" => {
                    self.pos += 1;
                    let mut items = Vec::new();
                    if !self.is("]") {
                        loop {
                            if self.eat("...") { items.push(Expr::Spread(Box::new(self.expr(1)?))); }
                            else { items.push(self.expr(1)?); }
                            if !self.eat(",") { break; }
                        }
                    }
                    self.expect("]")?;
                    Ok(Expr::Array(items))
                }
                "{" => {
                    self.pos += 1;
                    let mut props = Vec::new();
                    while !self.is("}") && self.cur().kind != Kind::Eof {
                        if self.eat("...") {
                            let value = self.expr(1)?;
                            props.push(("...".into(), value));
                            if !self.eat(",") { break; }
                            continue;
                        }
                        let key = if self.cur().kind == Kind::Str || self.cur().kind == Kind::Num || self.cur().kind == Kind::BigInt {
                            let k = self.cur().text.clone(); self.pos += 1; k
                        } else { self.ident()? };
                        if matches!(key.as_str(), "get" | "set") && self.cur().kind == Kind::Ident && self.toks.get(self.pos + 1).map(|t| t.text.as_str()) == Some("(") {
                            let actual = self.ident()?;
                            let (params, body) = self.function_tail()?;
                            props.push((format!("__{}:{}", key, actual), Expr::Function { name: Some(actual), params, body }));
                        } else if self.eat(":") {
                            props.push((key, self.expr(1)?));
                        } else if self.is("(") {
                            // Object method shorthand: foo(a) { ... }
                            let (params, body) = self.function_tail()?;
                            props.push((key, Expr::Function { name: None, params, body }));
                        } else {
                            props.push((key.clone(), Expr::Ident(key)));
                        }
                        if !self.eat(",") { break; }
                    }
                    self.expect("}")?;
                    Ok(Expr::Object(props))
                }
                _ => Err(format!("unexpected token {:?}", t.text)),
            },
            Kind::Eof => Err("unexpected EOF".into()),
        }
    }
    fn class_stmt(&mut self) -> PResult<Stmt> {
        self.expect("class")?;
        let name = self.ident()?;
        let parent = if self.eat("extends") { Some(self.postfix()?) } else { None };
        self.expect("{")?;
        let mut methods = Vec::new();
        let mut statics = Vec::new();
        let mut private_fields = Vec::new();
        while !self.is("}") && self.cur().kind != Kind::Eof {
            let mut member_decorators = Vec::new();
            while self.is("@") { self.pos += 1; member_decorators.push(self.ident()?); }
            if self.is("#") {
                self.pos += 1;
                let field = self.ident()?;
                let init = if self.eat("=") { Some(self.expr(1)?) } else { None };
                self.eat(";");
                private_fields.push((field, init));
                continue;
            }
            let is_static = self.eat("static");
            let (key, function) = if self.cur().kind == Kind::Str || self.cur().kind == Kind::Num || self.cur().kind == Kind::BigInt {
                let k = self.cur().text.clone(); self.pos += 1;
                let (params, body) = self.function_tail()?;
                (k, Expr::Function { name: None, params, body })
            } else if self.is("#") {
                self.pos += 1;
                let k = format!("#{}", self.ident()?);
                let (params, body) = self.function_tail()?;
                (k, Expr::Function { name: None, params, body })
            } else {
                let k = self.ident()?;
                if matches!(k.as_str(), "get" | "set") && self.cur().kind == Kind::Ident {
                    let actual = self.ident()?;
                    let (params, body) = self.function_tail()?;
                    (format!("__{}:{}", k, actual), Expr::Function { name: Some(actual.clone()), params, body })
                } else {
                    let (params, body) = self.function_tail()?;
                    (k, Expr::Function { name: None, params, body })
                }
            };
            let mut function = function;
            for d in member_decorators.into_iter().rev() {
                function = Expr::Decorate { decorator: d, inner: Box::new(function) };
            }
            if is_static { statics.push((key, function)); } else { methods.push((key, function)); }
        }
        self.expect("}")?;
        Ok(Stmt::Class { name, parent, methods, statics, private_fields, decorators: Vec::new() })
    }

    fn module_spec(&mut self) -> PResult<String> {
        if self.cur().kind == Kind::Str { let s = self.cur().text.clone(); self.pos += 1; Ok(s) }
        else { Err(format!("expected module specifier, got {:?}", self.cur().text)) }
    }
    fn import_stmt(&mut self) -> PResult<Stmt> {
        self.expect("import")?;
        if self.cur().kind == Kind::Str {
            let spec = self.module_spec()?; self.eat(";");
            return Ok(Stmt::Import { spec, bindings: Vec::new(), default: None, namespace: None });
        }
        let mut default = None;
        let mut namespace = None;
        let mut bindings = Vec::new();
        if self.cur().kind == Kind::Ident && !self.is("from") && !self.is("as") {
            default = Some(self.ident()?);
            self.eat(",");
        }
        if self.eat("*") {
            self.expect("as")?; namespace = Some(self.ident()?);
        } else if self.eat("{") {
            while !self.is("}") && self.cur().kind != Kind::Eof {
                let imported = self.ident()?;
                let local = if self.eat("as") { self.ident()? } else { imported.clone() };
                bindings.push((imported, local));
                if !self.eat(",") { break; }
            }
            self.expect("}")?;
        }
        self.expect("from")?;
        let spec = self.module_spec()?; self.eat(";");
        Ok(Stmt::Import { spec, bindings, default, namespace })
    }
    fn export_stmt(&mut self) -> PResult<Stmt> {
        self.expect("export")?;
        if self.eat("default") {
            let value = self.expr(1)?; self.eat(";");
            return Ok(Stmt::Export { decl: None, names: Vec::new(), default: Some(value) });
        }
        if self.eat("{") {
            let mut names = Vec::new();
            while !self.is("}") && self.cur().kind != Kind::Eof {
                let local = self.ident()?;
                let exported = if self.eat("as") { self.ident()? } else { local.clone() };
                names.push((local, exported));
                if !self.eat(",") { break; }
            }
            self.expect("}")?;
            if self.eat("from") { let _ = self.module_spec()?; }
            self.eat(";");
            return Ok(Stmt::Export { decl: None, names, default: None });
        }
        let decl = match self.cur().text.as_str() {
            "var" | "let" | "const" => { let kind = self.cur().text.clone(); self.pos += 1; self.var_decl(&kind, true)? }
            "function" => { self.pos += 1; let name = self.ident()?; let (params, body) = self.function_tail()?; Stmt::Function { name, params, body } }
            "async" if matches!(self.toks.get(self.pos + 1).map(|t| t.text.as_str()), Some("function")) => {
                self.pos += 1; self.pos += 1; let name = self.ident()?; let (params, body) = self.function_tail()?; Stmt::Function { name, params, body }
            }
            "class" => self.class_stmt()?,
            other => return Err(format!("unsupported export {other}")),
        };
        let names = declared_names(&decl).into_iter().map(|n| (n.clone(), n)).collect();
        Ok(Stmt::Export { decl: Some(Box::new(decl)), names, default: None })
    }
    fn switch_stmt(&mut self) -> PResult<Stmt> {
        self.expect("switch")?;
        self.expect("(")?;
        let expr = self.expr(0)?;
        self.expect(")")?;
        self.expect("{")?;
        let mut cases = Vec::new();
        while !self.is("}") && self.cur().kind != Kind::Eof {
            let label = if self.eat("case") {
                let value = self.expr(1)?;
                self.expect(":")?;
                Some(value)
            } else if self.eat("default") {
                self.expect(":")?;
                None
            } else { return Err(format!("expected case/default, got {:?}", self.cur().text)); };
            let mut body = Vec::new();
            while !self.is("case") && !self.is("default") && !self.is("}") && self.cur().kind != Kind::Eof {
                body.push(self.statement()?);
            }
            cases.push((label, body));
        }
        self.expect("}")?;
        Ok(Stmt::Switch { expr, cases })
    }
}

fn pat_names(pattern: &Pat, out: &mut Vec<String>) {
    match pattern {
        Pat::Ident(name) => out.push(name.clone()),
        Pat::Rest(inner) => pat_names(inner, out),
        Pat::Array(items) => for (item, _) in items { pat_names(item, out); },
        Pat::Object(items) => for (_, item, _) in items { pat_names(item, out); },
    }
}

fn declared_names(stmt: &Stmt) -> Vec<String> {
    match stmt {
        Stmt::Var { name, .. } | Stmt::Function { name, .. } | Stmt::GeneratorFunction { name, .. } | Stmt::Class { name, .. } => vec![name.clone()],
        Stmt::VarPat { pattern, .. } => { let mut out = Vec::new(); pat_names(pattern, &mut out); out }
        Stmt::Block(stmts) => stmts.iter().flat_map(declared_names).collect(),
        _ => Vec::new(),
    }
}

fn parse_template(text: &str) -> PResult<Expr> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        if start > 0 { parts.push(Expr::Str(rest[..start].to_string())); }
        let inner = &rest[start + 2..];
        let bytes = inner.as_bytes();
        let mut depth = 1usize;
        let mut end = bytes.len();
        let mut quote = 0u8;
        let mut i = 0usize;
        while i < bytes.len() {
            let c = bytes[i];
            if quote != 0 {
                if c == b'\\' { i += 2; continue; }
                if c == quote { quote = 0; }
            } else if c == b'"' || c == b'\'' || c == b'`' {
                quote = c;
            } else if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth == 0 { end = i; break; }
            }
            i += 1;
        }
        parts.push(parse_expression(&inner[..end])?);
        rest = if end < bytes.len() { &inner[end + 1..] } else { "" };
    }
    if !rest.is_empty() { parts.push(Expr::Str(rest.to_string())); }
    if parts.is_empty() { parts.push(Expr::Str(String::new())); }
    Ok(Expr::Template(parts))
}

impl Expr {
    fn with_computed(self, prop: Expr) -> PResult<Expr> {
        match self {
            Expr::Member { obj, .. } => Ok(Expr::Index { obj, index: Box::new(prop) }),
            _ => Err("bad computed member".into()),
        }
    }
}
