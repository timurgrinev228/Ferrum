//! JavaScript lexer: identifiers, numbers, strings, templates and punctuators.

#[derive(Clone, Debug, PartialEq)]
pub enum Kind { Ident, Num, BigInt, Str, Template, Punct, Eof, Regex }

#[derive(Clone, Debug)]
pub struct Token { pub kind: Kind, pub text: String, pub num: f64, pub flags: String }

impl Token {
    fn new(kind: Kind, text: impl Into<String>) -> Self { Self { kind, text: text.into(), num: 0.0, flags: String::new() } }
    pub fn is(&self, s: &str) -> bool { self.text == s }
}

fn regex_allowed(prev: Option<&Token>) -> bool {
    match prev {
        None => true,
        Some(t) => {
            let k = t.text.as_str();
            matches!(k, "(" | "[" | "{" | "," | ";" | "=" | ":" | "!" | "&&" | "||" | "?" | "return" | "case" | "typeof" | "in" | "of" | "new" | "delete" | "void" | "==" | "===" | "!=" | "!==" | "=>" | "+" | "-" | "*" | "%" | "<" | ">" | "<=" | ">=")
        }
    }
}

pub fn lex(src: &str) -> Vec<Token> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' { i += 1; }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(b.len());
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).map(|x| x.is_ascii_digit()).unwrap_or(false)) {
            let start = i;
            if c == b'0' && matches!(b.get(i + 1), Some(b'x') | Some(b'X')) {
                i += 2;
                while i < b.len() && b[i].is_ascii_hexdigit() { i += 1; }
                let big = b.get(i) == Some(&b'n');
                if big { i += 1; }
                let text = String::from_utf8_lossy(&b[start..i]).into_owned();
                if big {
                    out.push(Token { kind: Kind::BigInt, text: text.trim_end_matches('n').into(), num: 0.0, flags: String::new() });
                } else {
                    let num = u64::from_str_radix(&text[2..], 16).unwrap_or(0) as f64;
                    out.push(Token { kind: Kind::Num, text, num, flags: String::new() });
                }
                continue;
            }
            while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            if b.get(i) == Some(&b'.') { i += 1; while i < b.len() && b[i].is_ascii_digit() { i += 1; } }
            if matches!(b.get(i), Some(b'e') | Some(b'E')) {
                i += 1;
                if matches!(b.get(i), Some(b'+') | Some(b'-')) { i += 1; }
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            }
            let big = b.get(i) == Some(&b'n');
            if big { i += 1; }
            let text = String::from_utf8_lossy(&b[start..i]).into_owned();
            if big {
                out.push(Token { kind: Kind::BigInt, text: text.trim_end_matches('n').into(), num: 0.0, flags: String::new() });
            } else {
                let num = text.trim_end_matches('n').parse().unwrap_or(0.0);
                out.push(Token { kind: Kind::Num, text, num, flags: String::new() });
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' || c >= 0x80 {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'$') || b[i] >= 0x80) { i += 1; }
            out.push(Token::new(Kind::Ident, String::from_utf8_lossy(&b[start..i]).into_owned()));
            continue;
        }
        if c == b'\'' || c == b'"' || c == b'`' {
            let quote = c;
            i += 1;
            let mut s = String::new();
            while i < b.len() && b[i] != quote {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        b'n' => s.push('\n'), b't' => s.push('\t'), b'r' => s.push('\r'),
                        b'b' => s.push('\x08'), b'f' => s.push('\x0c'), b'v' => s.push('\x0b'),
                        b'0' => s.push('\0'),
                        b'x' => {
                            if i + 2 < b.len() {
                                if let Ok(v) = u8::from_str_radix(&String::from_utf8_lossy(&b[i+1..i+3]), 16) { s.push(v as char); i += 2; }
                            }
                        }
                        b'u' => {
                            if i + 4 < b.len() {
                                if let Ok(v) = u32::from_str_radix(&String::from_utf8_lossy(&b[i+1..i+5]), 16) {
                                    if let Some(ch) = char::from_u32(v) { s.push(ch); }
                                    i += 4;
                                }
                            }
                        }
                        other => s.push(other as char),
                    }
                    i += 1;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            if i < b.len() { i += 1; }
            let kind = if quote == b'`' { Kind::Template } else { Kind::Str };
            out.push(Token { kind, text: s, num: 0.0, flags: String::new() });
            continue;
        }
        // Regex literal (JavaScript) — pattern, flags and position preserved.
        if c == b'/' && regex_allowed(out.last()) {
            i += 1;
            let mut pattern = String::new();
            let mut in_class = false;
            let mut closed = false;
            while i < b.len() {
                let ch = b[i];
                if ch == b'\\' && i + 1 < b.len() {
                    pattern.push(ch as char);
                    pattern.push(b[i + 1] as char);
                    i += 2;
                    continue;
                }
                if ch == b'[' { in_class = true; }
                if ch == b']' { in_class = false; }
                if ch == b'/' && !in_class { i += 1; closed = true; break; }
                pattern.push(ch as char);
                i += 1;
            }
            if closed {
                let start = i;
                while i < b.len() && b[i].is_ascii_alphabetic() { i += 1; }
                let flags = String::from_utf8_lossy(&b[start..i]).into_owned();
                out.push(Token { kind: Kind::Regex, text: pattern, num: 0.0, flags });
                continue;
            }
        }
        const OPS: &[&str] = &[
            "===", "!==", ">>>", "**=", "<<=", ">>=", "&&=", "||=", "??=", "?.",
            "==", "!=", "<=", ">=", "&&", "||", "??", "=>", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
            "<<", ">>", "**", "...",
            "+", "-", "*", "/", "%", "=", "<", ">", "!", "~", "?", ":", ";", ",", ".", "(", ")", "{", "}", "[", "]", "&", "|", "^", "#", "@",
        ];
        let rest = &src[i..];
        let op = OPS.iter().find(|o| rest.starts_with(**o)).copied().unwrap_or("");
        if op.is_empty() {
            i += src[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            continue;
        }
        i += op.len();
        out.push(Token::new(Kind::Punct, op));
    }
    out.push(Token::new(Kind::Eof, ""));
    out
}
