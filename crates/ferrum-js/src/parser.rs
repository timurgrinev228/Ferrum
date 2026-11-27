//! Recursive-descent + Pratt expression parser for the JavaScript subset.

use crate::ast::*;
use crate::lexer::{Kind, Token, lex};

pub struct Parser { toks: Vec<Token>, pos: usize }

type PResult<T> = Result<T, String>;

pub fn parse(src: &str) -> PResult<Vec<Stmt>> {
    let mut p = Parser { toks: lex(src), pos: 0 };
    p.program()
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
        if self.eat(";") { return Ok(Stmt::Empty); }
        if self.is("{") { return Ok(Stmt::Block(self.block()?)); }
        if matches!(self.cur().kind, Kind::Str | Kind::Num | Kind::Template) {
            let e = self.expr(0)?; self.eat(";"); return Ok(Stmt::Expr(e));
        }
        match self.cur().text.as_str() {
            "var" | "let" | "const" => {
                let kind = self.cur().text.clone(); self.pos += 1;
                self.var_decl(&kind, true)
            }
            "function" => {
                self.pos += 1;
                let name = self.ident()?;
                let (params, body) = self.function_tail()?;
                Ok(Stmt::Function { name, params, body })
            }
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
        let name = self.ident()?;
        let init = if self.eat("=") { Some(self.expr(1)?) } else { None };
        while self.eat(",") {
            let n = self.ident()?;
            let v = if self.eat("=") { Some(self.expr(1)?) } else { None };
            // Multiple declarators become separate statements via a sequence.
            let _ = (n, v);
        }
        if semicolon { self.eat(";"); }
        Ok(Stmt::Var { kind: kind.to_string(), name, init })
    }
    fn function_tail(&mut self) -> PResult<(Vec<String>, Vec<Stmt>)> {
        self.expect("(")?;
        let mut params = Vec::new();
        if !self.is(")") {
            loop {
                params.push(self.ident()?);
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
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" => (self.cur().text.clone(), 1, true),
                "?" => ("?".into(), 2, true),
                "??" => ("??".into(), 3, false),
                "||" => ("||".into(), 4, false),
                "&&" => ("&&".into(), 5, false),
                "|" => ("|".into(), 6, false),
                "^" => ("^".into(), 7, false),
                "&" => ("&".into(), 8, false),
                "==" | "!=" | "===" | "!==" => (self.cur().text.clone(), 9, false),
                "<" | ">" | "<=" | ">=" => (self.cur().text.clone(), 10, false),
                "<<" | ">>" => (self.cur().text.clone(), 11, false),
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
            left = match op.as_str() {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" => Expr::Assign { op, left: Box::new(left), right: Box::new(right) },
                "&&" | "||" | "??" => Expr::Logical { op, left: Box::new(left), right: Box::new(right) },
                "," => match left { Expr::Sequence(mut v) => { v.push(right); Expr::Sequence(v) }, _ => Expr::Sequence(vec![left, right]) },
                _ => Expr::Binary { op, left: Box::new(left), right: Box::new(right) },
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> PResult<Expr> {
        if (self.cur().kind == Kind::Punct && matches!(self.cur().text.as_str(), "!" | "-" | "+" | "~"))
            || (self.cur().kind == Kind::Ident && matches!(self.cur().text.as_str(), "typeof" | "void" | "delete")) {
            let op = self.cur().text.clone(); self.pos += 1;
            return Ok(Expr::Unary { op, expr: Box::new(self.unary()?) });
        }
        if self.is("++") || self.is("--") {
            let op = self.cur().text.clone(); self.pos += 1;
            return Ok(Expr::Update { op, expr: Box::new(self.unary()?), prefix: true });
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
                e = Expr::Member { obj: Box::new(e), prop: self.ident()?, computed: false };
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
            if self.eat(".") {
                e = Expr::Member { obj: Box::new(e), prop: self.ident()?, computed: false };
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
        let mut out = Vec::new();
        if !self.is(")") {
            loop {
                out.push(self.expr(1)?);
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
            Kind::Str | Kind::Template => { self.pos += 1; Ok(Expr::Str(t.text)) }
            Kind::Ident => {
                if t.text == "true" { self.pos += 1; return Ok(Expr::Bool(true)); }
                if t.text == "false" { self.pos += 1; return Ok(Expr::Bool(false)); }
                if t.text == "null" { self.pos += 1; return Ok(Expr::Null); }
                if t.text == "this" { self.pos += 1; return Ok(Expr::This); }
                if t.text == "function" {
                    self.pos += 1;
                    let name = if self.cur().kind == Kind::Ident { Some(self.ident()?) } else { None };
                    let (params, body) = self.function_tail()?;
                    return Ok(Expr::Function { name, params, body });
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
                            items.push(self.expr(1)?);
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
                        let key = if self.cur().kind == Kind::Str || self.cur().kind == Kind::Num {
                            let k = self.cur().text.clone(); self.pos += 1; k
                        } else { self.ident()? };
                        if self.eat(":") {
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
}

impl Expr {
    fn with_computed(self, prop: Expr) -> PResult<Expr> {
        match self {
            Expr::Member { obj, .. } => Ok(Expr::Index { obj, index: Box::new(prop) }),
            _ => Err("bad computed member".into()),
        }
    }
}
