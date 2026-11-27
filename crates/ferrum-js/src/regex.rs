//! Minimal JavaScript-compatible regex engine.
//!
//! Compiles a pattern to a bytecode program and runs a backtracking VM with a
//! memoized failure cache (guards against catastrophic backtracking and
//! empty-body loops). Supported syntax: alternation, groups (capturing,
//! non-capturing `(?:`), named captures `(?<name>)`), quantifiers
//! `* + ? {n} {n,} {n,m}` (greedy and lazy), character classes with ranges and
//! shorthand (`\d \D \w \W \s \S`), dot, anchors `^ $ \b \B`, backreferences
//! `\1`-`\9`, and escapes. Flags: `i g m s`.

#[derive(Debug, Clone, Copy, Default)]
pub struct Flags {
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dotall: bool,
}

#[derive(Debug, Clone)]
pub struct Regex {
    prog: Vec<Inst>,
    n_groups: usize,
    pub flags: Flags,
    pub source: String,
}

#[derive(Debug, Clone)]
enum Inst {
    Char(char),
    Class { items: Vec<ClassItem>, negated: bool },
    Any,
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Match,
    StartText,
    EndText,
    WordBoundary,
    NotWordBoundary,
    Backref(usize),
}

#[derive(Debug, Clone)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Debug)]
enum ParseErr {
    Unclosed,
    NothingToRepeat,
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    n_groups: usize,
    group_names: Vec<Option<String>>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> { self.chars.get(self.pos).copied() }
    fn bump(&mut self) -> Option<char> { let c = self.peek(); self.pos += 1; c }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) { self.pos += 1; true } else { false }
    }

    // alternation := seq ('|' seq)*
    fn parse_alt(&mut self) -> Result<Vec<Vec<Inst>>, ParseErr> {
        let mut alts = vec![self.parse_seq()?];
        while self.eat('|') {
            alts.push(self.parse_seq()?);
        }
        Ok(alts)
    }

    fn parse_seq(&mut self) -> Result<Vec<Inst>, ParseErr> {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' { break; }
            let atom = self.parse_atom()?;
            let mut atom = self.parse_quantifier(atom)?;
            // fragments compile in their own coordinates; rebase to this seq
            rebase(&mut atom, out.len());
            out.extend(atom);
        }
        Ok(out)
    }

    // wrap a single atom in repetition instructions
    fn parse_quantifier(&mut self, atom: Vec<Inst>) -> Result<Vec<Inst>, ParseErr> {
        let (min, max) = match self.peek() {
            Some('*') => { self.pos += 1; (0, None) }
            Some('+') => { self.pos += 1; (1, None) }
            Some('?') => { self.pos += 1; (0, Some(1)) }
            Some('{') => {
                // {n} {n,} {n,m}; not a quantifier if malformed (JS treats "{x" literally)
                let save = self.pos;
                self.pos += 1;
                let n = self.parse_int();
                let (lo, hi) = match (n, self.peek()) {
                    (Some(lo), Some('}')) => { self.pos += 1; (lo, Some(lo)) }
                    (Some(lo), Some(',')) => {
                        self.pos += 1;
                        match (self.parse_int(), self.peek()) {
                            (Some(hi), Some('}')) if hi >= lo => { self.pos += 1; (lo, Some(hi)) }
                            (None, Some('}')) => { self.pos += 1; (lo, None) }
                            _ => { self.pos = save; return Ok(atom); }
                        }
                    }
                    _ => { self.pos = save; return Ok(atom); }
                };
                (lo, hi)
            }
            _ => return Ok(atom),
        };
        if atom.is_empty() { return Err(ParseErr::NothingToRepeat); }
        let greedy = !self.eat('?');
        Ok(compile_repeat(&atom, min, max, greedy))
    }

    fn parse_int(&mut self) -> Option<u32> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) { self.pos += 1; }
        if self.pos == start { return None; }
        self.chars[start..self.pos].iter().collect::<String>().parse().ok()
    }

    fn parse_atom(&mut self) -> Result<Vec<Inst>, ParseErr> {
        let c = self.bump().ok_or(ParseErr::Unclosed)?;
        Ok(match c {
            '(' => {
                let capture = if self.peek() == Some('?') {
                    // (?  (?=  (?!  (?:  (?<  (?<=  (?<!  — lookaround unsupported: treat (?:-style groups
                    self.pos += 1;
                    match self.peek() {
                        Some(':') => { self.pos += 1; None }
                        Some('<') => {
                            self.pos += 1;
                            // (?<= (?<! are lookbehind — not supported, skip name parse and treat as plain group
                            if matches!(self.peek(), Some('=') | Some('!')) { self.pos += 1; }
                            let name_start = self.pos;
                            while self.peek().is_some() && self.peek() != Some('>') { self.pos += 1; }
                            let name = self.chars[name_start..self.pos].iter().collect::<String>();
                            self.pos += 1; // '>'
                            Some(name)
                        }
                        // lookahead / other extensions: parse body, match it (approximation)
                        _ => None,
                    }
                } else {
                    Some(String::new())
                };
                match capture {
                    Some(name) => {
                        // group 0 is the whole match; captures start at 1
                        let idx = self.n_groups + 1;
                        self.n_groups += 1;
                        self.group_names.push(Some(name));
                        let body = self.parse_alt()?;
                        if !self.eat(')') { return Err(ParseErr::Unclosed); }
                        let mut body_code = link_alts(body);
                        rebase(&mut body_code, 1); // body sits after the open Save
                        let mut code = vec![Inst::Save(idx * 2)];
                        code.extend(body_code);
                        code.push(Inst::Save(idx * 2 + 1));
                        code
                    }
                    None => {
                        let body = self.parse_alt()?;
                        if !self.eat(')') { return Err(ParseErr::Unclosed); }
                        link_alts(body)
                    }
                }
            }
            ')' => return Err(ParseErr::Unclosed),
            '[' => {
                let (items, negated) = self.parse_class()?;
                vec![Inst::Class { items, negated }]
            }
            '.' => vec![Inst::Any],
            '^' => vec![Inst::StartText],
            '$' => vec![Inst::EndText],
            '\\' => vec![self.parse_escape()?],
            '*' | '+' | '?' => return Err(ParseErr::NothingToRepeat),
            _ => vec![Inst::Char(c)],
        })
    }

    fn parse_escape(&mut self) -> Result<Inst, ParseErr> {
        let c = self.bump().ok_or(ParseErr::Unclosed)?;
        Ok(match c {
            'd' => Inst::Class { items: vec![ClassItem::Digit(false)], negated: false },
            'D' => Inst::Class { items: vec![ClassItem::Digit(true)], negated: false },
            'w' => Inst::Class { items: vec![ClassItem::Word(false)], negated: false },
            'W' => Inst::Class { items: vec![ClassItem::Word(true)], negated: false },
            's' => Inst::Class { items: vec![ClassItem::Space(false)], negated: false },
            'S' => Inst::Class { items: vec![ClassItem::Space(true)], negated: false },
            'b' => Inst::WordBoundary,
            'B' => Inst::NotWordBoundary,
            'n' => Inst::Char('\n'),
            't' => Inst::Char('\t'),
            'r' => Inst::Char('\r'),
            'f' => Inst::Char('\x0c'),
            'v' => Inst::Char('\x0b'),
            '0' => Inst::Char('\0'),
            '1'..='9' => Inst::Backref(c as usize - '0' as usize), // group number is 1-based
            'x' => {
                let h: String = self.chars[self.pos..(self.pos + 2).min(self.chars.len())].iter().collect();
                if h.len() == 2 {
                    self.pos += 2;
                    Inst::Char(u8::from_str_radix(&h, 16).map(|b| b as char).unwrap_or('x'))
                } else { Inst::Char('x') }
            }
            'u' => {
                let h: String = self.chars[self.pos..(self.pos + 4).min(self.chars.len())].iter().collect();
                if h.len() == 4 {
                    self.pos += 4;
                    Inst::Char(u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('u'))
                } else { Inst::Char('u') }
            }
            other => Inst::Char(other),
        })
    }

    fn parse_class(&mut self) -> Result<(Vec<ClassItem>, bool), ParseErr> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let c = self.bump().ok_or(ParseErr::Unclosed)?;
            if c == ']' && !first { break; }
            first = false;
            let lit = if c == '\\' {
                let e = self.bump().ok_or(ParseErr::Unclosed)?;
                match e {
                    'd' => { items.push(ClassItem::Digit(false)); continue; }
                    'D' => { items.push(ClassItem::Digit(true)); continue; }
                    'w' => { items.push(ClassItem::Word(false)); continue; }
                    'W' => { items.push(ClassItem::Word(true)); continue; }
                    's' => { items.push(ClassItem::Space(false)); continue; }
                    'S' => { items.push(ClassItem::Space(true)); continue; }
                    'n' => '\n', 't' => '\t', 'r' => '\r', 'f' => '\x0c', 'v' => '\x0b', 'b' => '\x08',
                    'x' => {
                        let h: String = self.chars[self.pos..(self.pos + 2).min(self.chars.len())].iter().collect();
                        if h.len() == 2 { self.pos += 2; u8::from_str_radix(&h, 16).map(|b| b as char).unwrap_or('x') } else { 'x' }
                    }
                    'u' => {
                        let h: String = self.chars[self.pos..(self.pos + 4).min(self.chars.len())].iter().collect();
                        if h.len() == 4 { self.pos += 4; u32::from_str_radix(&h, 16).ok().and_then(char::from_u32).unwrap_or('u') } else { 'u' }
                    }
                    other => other,
                }
            } else { c };
            // range: ch '-' ch (not last before ']')
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') && self.chars.get(self.pos + 1).is_some() {
                self.pos += 1;
                let hi = self.bump().ok_or(ParseErr::Unclosed)?;
                let hi = if hi == '\\' {
                    let e = self.bump().ok_or(ParseErr::Unclosed)?;
                    match e {
                        'n' => '\n', 't' => '\t', 'r' => '\r', 'f' => '\x0c', 'v' => '\x0b',
                        'x' => {
                            let h: String = self.chars[self.pos..(self.pos + 2).min(self.chars.len())].iter().collect();
                            if h.len() == 2 { self.pos += 2; u8::from_str_radix(&h, 16).map(|b| b as char).unwrap_or('x') } else { 'x' }
                        }
                        other => other,
                    }
                } else { hi };
                items.push(ClassItem::Range(lit, hi));
            } else {
                items.push(ClassItem::Ch(lit));
            }
        }
        Ok((items, negated))
    }
}

fn compile_repeat(atom: &[Inst], min: u32, max: Option<u32>, greedy: bool) -> Vec<Inst> {
    let mut out = Vec::new();
    for _ in 0..min {
        out.extend_from_slice(atom);
    }
    match max {
        Some(hi) => {
            // optional copies: (atom (atom ...)?)? — innermost optional, nested outward
            let opt = hi.saturating_sub(min);
            for _ in 0..opt {
                let body_len = atom.len() + 1; // body + trailing Jump
                let split_at = out.len();
                out.push(Inst::Split(0, 0)); // patched below
                let body_start = out.len();
                out.extend_from_slice(atom);
                out.push(Inst::Jump(0)); // patched below
                let next = out.len();
                // greedy: prefer body
                out[split_at] = if greedy { Inst::Split(body_start, next) } else { Inst::Split(next, body_start) };
                let jump_slot = out.len() - 1;
                if let Inst::Jump(t) = &mut out[jump_slot] { *t = next; }
                let _ = body_len;
            }
        }
        None => {
            let split_at = out.len();
            out.push(Inst::Split(0, 0));
            let body_start = out.len();
            out.extend_from_slice(atom);
            out.push(Inst::Jump(split_at));
            let next = out.len();
            out[split_at] = if greedy { Inst::Split(body_start, next) } else { Inst::Split(next, body_start) };
        }
    }
    out
}

// link alternation branches: a Split before each branch (except the last)
// falls through to the next branch's entry; every branch jumps to the end.
// Branch bodies are compiled in base-0 coordinates, so their internal branch
// targets are rebased by the body's start offset.
fn rebase(insts: &mut [Inst], delta: usize) {
    for inst in insts {
        match inst {
            Inst::Split(a, b) => { *a += delta; *b += delta; }
            Inst::Jump(t) => { *t += delta; }
            _ => {}
        }
    }
}

fn link_alts(alts: Vec<Vec<Inst>>) -> Vec<Inst> {
    if alts.len() == 1 { return alts.into_iter().next().unwrap(); }
    let mut out = Vec::new();
    let mut jumps = Vec::new();
    let n = alts.len();
    let mut prev_slot: Option<usize> = None;
    for (i, branch) in alts.into_iter().enumerate() {
        let entry = out.len();
        // the split placed before the previous branch skips to this entry
        if let Some(slot) = prev_slot.take() {
            if let Inst::Split(_, b) = &mut out[slot] { *b = entry; }
        }
        let mut branch = branch;
        rebase(&mut branch, entry);
        if i + 1 < n {
            let slot = out.len();
            out.push(Inst::Split(0, 0));
            if let Inst::Split(a, _) = &mut out[slot] { *a = slot + 1; } // preferred body follows
            prev_slot = Some(slot);
        }
        out.extend(branch);
        let j = out.len();
        out.push(Inst::Jump(0));
        jumps.push(j);
    }
    let end = out.len();
    for j in jumps {
        if let Inst::Jump(t) = &mut out[j] { *t = end; }
    }
    out
}

impl Regex {
    pub fn new(pattern: &str, flags: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = Parser { chars: &chars, pos: 0, n_groups: 0, group_names: Vec::new() };
        let alts = p.parse_alt().map_err(|e| match e {
            ParseErr::Unclosed => "unterminated pattern".to_string(),
            ParseErr::NothingToRepeat => "nothing to repeat".to_string(),
        })?;
        if p.pos != chars.len() { return Err("unmatched ')'".to_string()); }
        // body is compiled in base-0 coordinates; the prepended Save(0) shifts
        // every branch target by one slot, so patch them after the move
        let mut prog = vec![Inst::Save(0)];
        for mut inst in link_alts(alts) {
            match &mut inst {
                Inst::Split(a, b) => { *a += 1; *b += 1; }
                Inst::Jump(t) => { *t += 1; }
                _ => {}
            }
            prog.push(inst);
        }
        prog.push(Inst::Save(1));
        prog.push(Inst::Match);
        let flags = Flags {
            global: flags.contains('g'),
            ignore_case: flags.contains('i'),
            multiline: flags.contains('m'),
            dotall: flags.contains('s'),
        };
        Ok(Regex { prog, n_groups: p.n_groups, flags, source: pattern.to_string() })
    }

    /// Search for the first match at or after `start` (char index). Returns
    /// capture spans as (start, end) char indices; slot 0 is the whole match.
    pub fn exec(&self, text: &[char], start: usize) -> Option<Vec<Option<(usize, usize)>>> {
        let n_slots = (self.n_groups + 1) * 2;
        let mut fails: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
        for begin in start..=text.len() {
            let mut slots: Vec<Option<(usize, usize)>> = vec![None; n_slots];
            if let Some(spans) = self.run(text, begin, &mut slots, &mut fails) {
                return Some(spans);
            }
        }
        None
    }

    fn run(&self, text: &[char], begin: usize, slots: &mut Vec<Option<(usize, usize)>>,
           fails: &mut std::collections::HashSet<(usize, usize)>) -> Option<Vec<Option<(usize, usize)>>> {
        if std::env::var_os("RE_TRACE").is_some() {
            eprintln!("prog={:?}", self.prog);
        }
        #[derive(Clone)]
        struct Thread {
            pc: usize,
            sp: usize,
            slots: Vec<Option<(usize, usize)>>,
            // capture stack entries restored on backtracking
            saved: Vec<(usize, Option<(usize, usize)>)>,
        }
        let mut stack = vec![Thread { pc: 0, sp: begin, slots: slots.clone(), saved: Vec::new() }];
        while let Some(mut t) = stack.pop() {
            loop {
                if !fails.insert((t.pc, t.sp)) {
                    break; // this (pc, sp) already failed; backtrack
                }
                match self.prog.get(t.pc)? {
                    Inst::Match => {
                        // fold slot pairs into spans: slot 0 is the whole
                        // match, groups left open by abandoned paths unset
                        let end = t.sp;
                        let mut spans: Vec<Option<(usize, usize)>> = Vec::with_capacity(t.slots.len() / 2);
                        spans.push(Some((begin, end)));
                        let mut i = 2;
                        while i + 1 < t.slots.len() {
                            spans.push(match (t.slots[i], t.slots[i + 1]) {
                                (Some((s, _)), Some((_, e))) => Some((s, e)),
                                _ => None,
                            });
                            i += 2;
                        }
                        return Some(spans);
                    }
                    Inst::Char(c) => {
                        if t.sp < text.len() && ch_eq(text[t.sp], *c, self.flags.ignore_case) {
                            t.sp += 1; t.pc += 1;
                        } else { break; }
                    }
                    Inst::Any => {
                        if t.sp < text.len() && (self.flags.dotall || text[t.sp] != '\n') {
                            t.sp += 1; t.pc += 1;
                        } else { break; }
                    }
                    Inst::Class { items, negated } => {
                        if t.sp < text.len() && class_match(items, *negated, text[t.sp], self.flags.ignore_case) {
                            t.sp += 1; t.pc += 1;
                        } else { break; }
                    }
                    Inst::Split(a, b) => {
                        let mut alt = t.clone();
                        alt.pc = *b;
                        alt.saved.clear();
                        t.pc = *a;
                        t.saved.clear();
                        stack.push(alt);
                        continue;
                    }
                    Inst::Jump(x) => { t.pc = *x; }
                    Inst::Save(slot) => {
                        let idx = *slot;
                        t.saved.push((idx, t.slots[idx]));
                        t.slots[idx] = if idx % 2 == 0 { Some((t.sp, usize::MAX)) } else {
                            let open = t.slots[idx - 1].map(|(s, _)| s).unwrap_or(0);
                            Some((open, t.sp))
                        };
                        t.pc += 1;
                    }
                    Inst::StartText => {
                        let at_line_start = t.sp == 0 || (self.flags.multiline && text[t.sp - 1] == '\n');
                        if at_line_start { t.pc += 1; } else { break; }
                    }
                    Inst::EndText => {
                        let at_line_end = t.sp == text.len() || (self.flags.multiline && text[t.sp] == '\n');
                        if at_line_end { t.pc += 1; } else { break; }
                    }
                    Inst::WordBoundary | Inst::NotWordBoundary => {
                        let before = t.sp > 0 && is_word(text[t.sp - 1]);
                        let after = t.sp < text.len() && is_word(text[t.sp]);
                        let boundary = before != after;
                        let want = matches!(self.prog[t.pc], Inst::WordBoundary);
                        if boundary == want { t.pc += 1; } else { break; }
                    }
                    Inst::Backref(n) => {
                        let span = t.slots.get(n * 2).copied().flatten().and_then(|(s, _)| {
                            t.slots.get(n * 2 + 1).copied().flatten().map(|(_, e)| (s, e))
                        });
                        match span {
                            Some((s, e)) if e >= s => {
            let len = e.min(text.len()).saturating_sub(s);
                                if t.sp + len <= text.len()
                                    && (0..len).all(|i| ch_eq(text[t.sp + i], text[s + i], self.flags.ignore_case))
                                {
                                    t.sp += len; t.pc += 1;
                                } else { break; }
                            }
                            // unset group matches empty string
                            _ => { t.pc += 1; }
                        }
                    }
                }
            }
        }
        None
    }
}

fn ch_eq(a: char, b: char, ignore_case: bool) -> bool {
    if a == b { return true; }
    if ignore_case {
        return a.to_lowercase().eq(b.to_lowercase());
    }
    false
}

fn is_word(c: char) -> bool { c.is_ascii_alphanumeric() || c == '_' }

fn class_match(items: &[ClassItem], negated: bool, c: char, ic: bool) -> bool {
    let mut hit = false;
    for it in items {
        let m = match it {
            ClassItem::Ch(x) => ch_eq(*x, c, ic),
            ClassItem::Range(lo, hi) => {
                (c >= *lo && c <= *hi)
                    || (ic && (c.to_ascii_lowercase() >= lo.to_ascii_lowercase() && c.to_ascii_lowercase() <= hi.to_ascii_lowercase()))
            }
            ClassItem::Digit(neg) => c.is_ascii_digit() != *neg,
            ClassItem::Word(neg) => is_word(c) != *neg,
            ClassItem::Space(neg) => c.is_whitespace() != *neg,
        };
        if m { hit = true; break; }
    }
    hit != negated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pat: &str, flags: &str, text: &str, start: usize) -> Option<(usize, usize, Vec<Option<String>>)> {
        let re = Regex::new(pat, flags).unwrap();
        let chars: Vec<char> = text.chars().collect();
        re.exec(&chars, start).map(|spans| {
            let g = spans.iter().map(|s| s.map(|(a, b)| chars[a..b].iter().collect::<String>())).collect();
            (spans[0].unwrap().0, spans[0].unwrap().1, g)
        })
    }

    #[test]
    fn literals_and_classes() {
        assert_eq!(find("abc", "", "xxabcxx", 0).map(|m| m.0), Some(2));
        assert_eq!(find(r"\d+", "", "a123b", 0).map(|m| (m.0, m.1)), Some((1, 4)));
        assert_eq!(find(r"[a-c]+", "", "zcay", 0).map(|m| m.2[0].clone()), Some(Some("ca".to_string())));
        assert_eq!(find(r"[^a-z]+", "", "ab12cd", 0).map(|m| (m.0, m.1)), Some((2, 4)));
        assert!(find(".", "", "\n", 0).is_none());
        assert!(find(".", "s", "\n", 0).is_some());
    }

    #[test]
    fn alternation_groups_backrefs() {
        assert_eq!(find("cat|dog", "", "hotdog", 0).map(|m| m.2[0].clone()), Some(Some("dog".to_string())));
        assert_eq!(find(r"(\w+)@(\w+)", "", "me@host", 0).map(|m| (m.2[1].clone().unwrap(), m.2[2].clone().unwrap())), Some(("me".into(), "host".into())));
        assert_eq!(find(r"(\w)\1", "", "abbc", 0).map(|m| m.2[0].clone()), Some(Some("bb".to_string())));
        assert_eq!(find("(?:ab)+", "", "ababab", 0).map(|m| (m.0, m.1)), Some((0, 6)));
    }

    #[test]
    fn quantifiers() {
        assert_eq!(find("a{2,3}", "", "aaaa", 0).map(|m| (m.0, m.1)), Some((0, 3)));
        assert_eq!(find("a{2}", "", "aaa", 0).map(|m| (m.0, m.1)), Some((0, 2)));
        // lazy prefers shortest
        assert_eq!(find("<.+?>", "", "<a><b>", 0).map(|m| (m.0, m.1)), Some((0, 3)));
        assert_eq!(find("<.+>", "", "<a><b>", 0).map(|m| (m.0, m.1)), Some((0, 6)));
        assert_eq!(find("colou?r", "", "color colour", 0).map(|m| m.0), Some(0));
        assert_eq!(find(r"\bword\b", "", "a word here", 0).map(|m| (m.0, m.1)), Some((2, 6)));
    }

    #[test]
    fn anchors_and_flags() {
        assert_eq!(find("^ab", "", "abab", 0).map(|m| m.0), Some(0));
        assert_eq!(find("^b", "m", "ab\nb", 0).map(|m| m.0), Some(3));
        assert_eq!(find("b$", "m", "ab\nb", 0).map(|m| m.0), Some(1)); // first line-end match wins
        let re = Regex::new("ABC", "i").unwrap();
        let chars: Vec<char> = "xabc".chars().collect();
        assert!(re.exec(&chars, 0).is_some());
        // catastrophic pattern stays fast thanks to memoization
        let t: Vec<char> = "a".repeat(40).chars().collect();
        let re = Regex::new("(a+)+b", "").unwrap();
        assert!(re.exec(&t, 0).is_none());
    }

    #[test]
    fn errors() {
        assert!(Regex::new("a(", "").is_err());
        assert!(Regex::new("a)", "").is_err());
        assert!(Regex::new("*a", "").is_err());
    }
}
