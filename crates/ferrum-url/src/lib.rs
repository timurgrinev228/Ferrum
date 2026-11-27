//! WHATWG-flavoured URL parser and resolver, written from scratch.
//!
//! Supports `http`, `https`, `ws`, `wss`, `ftp`, `file`, `data`, `about` and
//! arbitrary non-special schemes. Includes basic IDNA/punycode, percent
//! encoding, path normalization, tuple origins and relative resolution.
//! No external dependencies.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Host {
    Domain(String),
    Ipv4(Ipv4Addr),
    Ipv6(Ipv6Addr),
}

impl Host {
    pub fn as_str(&self) -> String {
        match self {
            Host::Domain(d) => d.clone(),
            Host::Ipv4(v) => v.to_string(),
            Host::Ipv6(v) => format!("[{v}]"),
        }
    }

    pub fn is_ip(&self) -> bool {
        matches!(self, Host::Ipv4(_) | Host::Ipv6(_))
    }

    pub fn is_domain(&self) -> bool {
        matches!(self, Host::Domain(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub username: String,
    pub password: Option<String>,
    pub host: Host,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
    /// Opaque-path URLs (`data:`, `about:`, `mailto:` ...) cannot be bases.
    pub cannot_be_a_base: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "url parse error: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

fn err<T>(msg: impl Into<String>) -> Result<T, ParseError> {
    Err(ParseError(msg.into()))
}

// ---------------------------------------------------------------------------
// percent encoding
// ---------------------------------------------------------------------------

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn is_c0(c: u8) -> bool {
    c < 0x20 || c == 0x7f
}

/// Percent-decode a byte string. Invalid sequences are left verbatim.
pub fn percent_decode(input: &str) -> Vec<u8> {
    let b = input.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

pub fn percent_decode_str(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode(input)).into_owned()
}

pub fn percent_encode_bytes(input: &[u8], keep: impl Fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(input.len());
    for &c in input {
        if keep(c) {
            out.push(c as char);
        } else {
            out.push('%');
            out.push(HEX[(c >> 4) as usize] as char);
            out.push(HEX[(c & 15) as usize] as char);
        }
    }
    out
}

/// Encode everything outside the unreserved set (RFC 3986).
pub fn percent_encode(input: &str) -> String {
    percent_encode_bytes(input.as_bytes(), |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~')
    })
}

/// Like `percent_encode_bytes`, but keeps already-correct `%XX` escapes.
fn encode_component(input: &str, keep: impl Fn(u8) -> bool) -> String {
    let b = input.as_bytes();
    let mut out = String::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && hex(b[i + 1]).is_some() && hex(b[i + 2]).is_some() {
            out.push('%');
            out.push(b[i + 1] as char);
            out.push(b[i + 2] as char);
            i += 3;
            continue;
        }
        if keep(b[i]) {
            out.push(b[i] as char);
        } else {
            out.push('%');
            out.push(HEX[(b[i] >> 4) as usize] as char);
            out.push(HEX[(b[i] & 15) as usize] as char);
        }
        i += 1;
    }
    out
}

fn userinfo_keep(c: u8) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b'-' | b'.' | b'_' | b'~'
        )
}

fn path_keep(c: u8) -> bool {
    userinfo_keep(c)
        || matches!(
            c,
            b'/' | b':' | b';' | b'=' | b'@' | b'[' | b']' | b'^' | b'|'
        )
}

fn query_keep(c: u8, special: bool) -> bool {
    path_keep(c)
        || matches!(c, b'?' | b'`' | b'{' | b'}')
        || (special && c == b'\'')
}

fn fragment_keep(c: u8) -> bool {
    c.is_ascii_graphic() && !matches!(c, b'"' | b'<' | b'>' | b'`')
}

fn opaque_keep(c: u8) -> bool {
    fragment_keep(c)
}

fn encode_userinfo(raw: &str) -> String {
    encode_component(raw, userinfo_keep)
}

fn encode_path(raw: &str, _special: bool, _file: bool) -> String {
    encode_component(raw, path_keep)
}

fn encode_query(raw: &str, special: bool) -> String {
    encode_component(raw, |c| query_keep(c, special))
}

fn encode_fragment(raw: &str) -> String {
    encode_component(raw, fragment_keep)
}

// ---------------------------------------------------------------------------
// punycode / IDNA
// ---------------------------------------------------------------------------

fn digit_to_char(d: u32) -> char {
    if d < 26 {
        (b'a' + d as u8) as char
    } else {
        (b'0' + (d - 26) as u8) as char
    }
}

fn char_to_digit(c: u8) -> Option<u32> {
    match c {
        b'a'..=b'z' => Some((c - b'a') as u32),
        b'A'..=b'Z' => Some((c - b'A') as u32),
        b'0'..=b'9' => Some((c - b'0' + 26) as u32),
        _ => None,
    }
}

fn adapt(mut delta: u32, numpoints: u32, firsttime: bool) -> u32 {
    if firsttime {
        delta /= 700;
    } else {
        delta /= 2;
    }
    delta += delta / numpoints;
    let mut k = 0u32;
    while delta > ((36 - 1) * 26) / 2 {
        delta /= 35;
        k += 36;
    }
    k + (36 * delta) / (delta + 38)
}

/// RFC 3492 punycode encoder.
pub fn punycode_encode(input: &str) -> String {
    let chars: Vec<u32> = input.chars().map(|c| c as u32).collect();
    let mut out = String::new();
    let basic: Vec<u32> = chars.iter().copied().filter(|c| *c < 0x80).collect();
    for &c in &basic {
        out.push(c as u8 as char);
    }
    let b = basic.len();
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let mut n = 0x80u32;
    let mut delta = 0u32;
    let mut bias = 72u32;
    while h < chars.len() {
        let m = chars
            .iter()
            .map(|&c| if c >= n { c } else { u32::MAX })
            .min()
            .unwrap_or(u32::MAX);
        if m == u32::MAX {
            break;
        }
        delta = delta.saturating_add((m - n).saturating_mul(h as u32 + 1));
        n = m;
        for &c in &chars {
            if c < n {
                delta = delta.saturating_add(1);
            }
            if c == n {
                let mut q = delta;
                let mut k = 36u32;
                loop {
                    let t = if k <= bias {
                        1
                    } else if k >= bias + 26 {
                        26
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(digit_to_char(t + (q - t) % (36 - t)));
                    q = (q - t) / (36 - t);
                    k += 36;
                }
                out.push(digit_to_char(q));
                bias = adapt(delta, h as u32 + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta = delta.saturating_add(1);
        n = n.saturating_add(1);
    }
    out
}

/// RFC 3492 punycode decoder. Returns `None` on malformed input.
pub fn punycode_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let split = input.rfind('-').unwrap_or(bytes.len());
    if bytes[..split].iter().any(|c| *c >= 0x80) {
        return None;
    }
    let mut out: Vec<u32> = bytes[..split].iter().map(|c| *c as u32).collect();
    let mut idx = if split < bytes.len() { split + 1 } else { bytes.len() };
    let mut n = 0x80u32;
    let mut bias = 72u32;
    let mut i = 0u32;
    while idx < bytes.len() {
        let oldi = i;
        let mut w = 1u32;
        let mut k = 36u32;
        loop {
            if idx >= bytes.len() {
                return None;
            }
            let digit = char_to_digit(bytes[idx])?;
            idx += 1;
            i = i.checked_add(digit.checked_mul(w)?)?;
            let t = if k <= bias {
                1
            } else if k >= bias + 26 {
                26
            } else {
                k - bias
            };
            if digit < t {
                break;
            }
            w = w.checked_mul(36 - t)?;
            k = k.checked_add(36)?;
        }
        let delta = i.checked_sub(oldi)?;
        let out_len = out.len() as u32 + 1;
        bias = adapt(delta, out_len, oldi == 0);
        // `delta` is the generalized integer from the encoder. Its quotient
        // gives the code point jump from `n`; its remainder is the insertion
        // index among the code points decoded so far.
        let cp = n.checked_add(delta / out_len)?;
        let index = (delta % out_len) as usize;
        if index > out.len() {
            return None;
        }
        out.insert(index, cp);
        n = cp.checked_add(1)?;
    }
    let mut s = String::new();
    for cp in out {
        s.push(char::from_u32(cp)?);
    }
    Some(s)
}

fn split_domain_labels(domain: &str) -> Vec<&str> {
    domain
        .split(|c: char| matches!(c, '.' | '\u{3002}' | '\u{ff0e}' | '\u{ff61}'))
        .collect()
}

fn forbid_domain_char(c: char) -> bool {
    let u = c as u32;
    u <= 0x1f
        || u == 0x7f
        || c.is_ascii_whitespace()
        || matches!(
            c,
            '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|'
        )
}

fn map_label(label: &str) -> Result<String, ParseError> {
    let mut mapped = String::with_capacity(label.len());
    for ch in label.chars() {
        if forbid_domain_char(ch) {
            return err("forbidden domain character");
        }
        let u = ch as u32;
        // Fullwidth ASCII forms map onto their ASCII counterparts.
        if (0xff01..=0xff5e).contains(&u) {
            mapped.push(char::from_u32(u - 0xfee0).unwrap());
        } else if u == 0x3000 {
            mapped.push(' ');
        } else {
            for lc in ch.to_lowercase() {
                mapped.push(lc);
            }
        }
    }
    Ok(mapped)
}

/// IDNA ToASCII: map, split labels, punycode-encode non-ASCII labels.
pub fn domain_to_ascii(domain: &str) -> Result<String, ParseError> {
    let mut out = String::new();
    for label in split_domain_labels(domain) {
        if label.is_empty() {
            continue;
        }
        let mapped = map_label(label)?;
        if mapped.is_empty() {
            return err("empty domain label");
        }
        let ascii = if mapped.is_ascii() {
            mapped
        } else {
            format!("xn--{}", punycode_encode(&mapped))
        };
        if ascii.len() > 63 {
            return err("domain label too long");
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&ascii);
    }
    if out.is_empty() || out.len() > 253 {
        return err("invalid domain length");
    }
    Ok(out)
}

/// Reverse of `domain_to_ascii` for display purposes.
pub fn domain_to_unicode(domain: &str) -> Result<String, ParseError> {
    let mut out = String::new();
    for label in split_domain_labels(domain) {
        if label.is_empty() {
            continue;
        }
        let decoded = match label.to_ascii_lowercase().strip_prefix("xn--") {
            Some(rest) => punycode_decode(rest).ok_or_else(|| ParseError("bad punycode".into()))?,
            None => map_label(label)?,
        };
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&decoded);
    }
    Ok(out)
}

pub fn idna_to_ascii(domain: &str) -> Result<String, ParseError> {
    domain_to_ascii(domain)
}

pub fn idna_to_unicode(domain: &str) -> Result<String, ParseError> {
    domain_to_unicode(domain)
}

// ---------------------------------------------------------------------------
// hosts / ports
// ---------------------------------------------------------------------------

fn is_special(scheme: &str) -> bool {
    matches!(scheme, "ftp" | "file" | "http" | "https" | "ws" | "wss")
}

fn is_tuple_origin(scheme: &str) -> bool {
    matches!(scheme, "ftp" | "http" | "https" | "ws" | "wss")
}

fn default_port_for(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn parse_number(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if rest.is_empty() || !rest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(rest, 16).ok()
    } else if s.len() > 1 && s.starts_with('0') {
        if !s.bytes().all(|c| matches!(c, b'0'..=b'7')) {
            return None;
        }
        u64::from_str_radix(s, 8).ok()
    } else {
        if !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
}

/// WHATWG IPv4 parser: decimal, octal (`010`) and hex (`0x7f`) parts.
fn parse_ipv4(host: &str) -> Option<Ipv4Addr> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let nums: Vec<u64> = parts.iter().map(|p| parse_number(p)).collect::<Option<Vec<_>>>()?;
    let n = nums.len();
    for (i, num) in nums.iter().enumerate() {
        let max = if i + 1 == n {
            256u64.pow((5 - n) as u32) - 1
        } else {
            255
        };
        if *num > max {
            return None;
        }
    }
    let value: u32 = match n {
        1 => nums[0] as u32,
        2 => ((nums[0] << 24) | nums[1]) as u32,
        3 => ((nums[0] << 24) | (nums[1] << 16) | nums[2]) as u32,
        4 => ((nums[0] << 24) | (nums[1] << 16) | (nums[2] << 8) | nums[3]) as u32,
        _ => return None,
    };
    Some(Ipv4Addr::from(value))
}

fn looks_numeric_host(host: &str) -> bool {
    let mut saw_digit = false;
    for c in host.chars() {
        if c.is_ascii_digit() {
            saw_digit = true;
        } else if !(c == '.' || c.is_ascii_hexdigit() || c == 'x' || c == 'X') {
            return false;
        }
    }
    saw_digit
}

fn parse_host_port(hostport: &str) -> Result<(String, Option<u16>), ParseError> {
    if hostport.is_empty() {
        return err("empty host");
    }
    if hostport.starts_with('[') {
        let end = hostport
            .find(']')
            .ok_or_else(|| ParseError("unterminated IPv6".into()))?;
        let host = hostport[..=end].to_string();
        let rest = &hostport[end + 1..];
        let port = if rest.is_empty() {
            None
        } else {
            let p = rest
                .strip_prefix(':')
                .ok_or_else(|| ParseError("bad port".into()))?;
            if p.is_empty() {
                None
            } else if p.bytes().all(|c| c.is_ascii_digit()) {
                Some(p.parse::<u16>().map_err(|_| ParseError("bad port".into()))?)
            } else {
                return err("bad port");
            }
        };
        return Ok((host, port));
    }
    if let Some(i) = hostport.rfind(':') {
        let host = hostport[..i].to_string();
        let p = &hostport[i + 1..];
        if p.is_empty() {
            return Ok((host, None));
        }
        if !p.bytes().all(|c| c.is_ascii_digit()) {
            return err("bad port");
        }
        let port = p.parse::<u16>().map_err(|_| ParseError("bad port".into()))?;
        return Ok((host, Some(port)));
    }
    Ok((hostport.to_string(), None))
}

fn parse_host(raw: &str) -> Result<Host, ParseError> {
    if raw.starts_with('[') && raw.ends_with(']') {
        let inner = &raw[1..raw.len() - 1];
        let v = inner
            .parse::<Ipv6Addr>()
            .map_err(|_| ParseError("invalid IPv6 address".into()))?;
        return Ok(Host::Ipv6(v));
    }
    let decoded = percent_decode_str(raw);
    if let Some(v) = parse_ipv4(&decoded) {
        return Ok(Host::Ipv4(v));
    }
    if looks_numeric_host(&decoded) {
        return err("invalid IPv4 address");
    }
    let ascii = domain_to_ascii(&decoded)?;
    if let Some(v) = parse_ipv4(&ascii) {
        return Ok(Host::Ipv4(v));
    }
    Ok(Host::Domain(ascii))
}

// ---------------------------------------------------------------------------
// path / parsing helpers
// ---------------------------------------------------------------------------

fn preprocess(input: &str) -> String {
    let mut stripped = String::with_capacity(input.len());
    for ch in input.chars() {
        if !matches!(ch, '\t' | '\n' | '\r') {
            stripped.push(ch);
        }
    }
    let b = stripped.as_bytes();
    let mut start = 0;
    while start < b.len() && (is_c0(b[start]) || b[start] == b' ') {
        start += 1;
    }
    let mut end = b.len();
    while end > start && (is_c0(b[end - 1]) || b[end - 1] == b' ') {
        end -= 1;
    }
    stripped[start..end].to_string()
}

fn parse_scheme(input: &str) -> Result<(String, &str), ParseError> {
    let b = input.as_bytes();
    let i = b
        .iter()
        .position(|c| *c == b':')
        .ok_or_else(|| ParseError(format!("missing scheme in {input:?}")))?;
    if i == 0 || !b[0].is_ascii_alphabetic() {
        return err("invalid scheme");
    }
    if !b[1..i]
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
    {
        return err("invalid scheme");
    }
    Ok((input[..i].to_ascii_lowercase(), &input[i + 1..]))
}

fn split_fragment(s: &str) -> (&str, Option<String>) {
    match s.find('#') {
        Some(i) => (&s[..i], Some(s[i + 1..].to_string())),
        None => (s, None),
    }
}

fn split_query(s: &str) -> (&str, Option<String>) {
    match s.find('?') {
        Some(i) => (&s[..i], Some(s[i + 1..].to_string())),
        None => (s, None),
    }
}

fn parse_userinfo(authority: &str) -> Result<(String, Option<String>, &str), ParseError> {
    match authority.rfind('@') {
        Some(i) => {
            let u = &authority[..i];
            let (username, password) = match u.find(':') {
                Some(j) => (
                    percent_decode_str(&u[..j]),
                    Some(percent_decode_str(&u[j + 1..])),
                ),
                None => (percent_decode_str(u), None),
            };
            Ok((username, password, &authority[i + 1..]))
        }
        None => Ok((String::new(), None, authority)),
    }
}

fn normalize_path(path: &str, special: bool, file: bool) -> String {
    let replaced: String;
    let path = if special || file {
        replaced = path.replace('\\', "/");
        replaced.as_str()
    } else {
        path
    };
    let leading = path.starts_with('/');
    let raw_segments: Vec<&str> = path.split('/').collect();
    let trailing = raw_segments
        .last()
        .map(|s| {
            let d = percent_decode_str(s).to_ascii_lowercase();
            s.is_empty() || d == "." || d == ".."
        })
        .unwrap_or(false);

    let mut segs: Vec<String> = Vec::new();
    for (i, seg) in raw_segments.iter().enumerate() {
        if leading && i == 0 {
            continue;
        }
        let decoded = percent_decode_str(seg).to_ascii_lowercase();
        match decoded.as_str() {
            "." => {}
            ".." => {
                segs.pop();
            }
            _ => segs.push(encode_path(seg, special, file)),
        }
    }
    let mut out = String::new();
    if leading {
        out.push('/');
    }
    out.push_str(&segs.join("/"));
    if trailing && !out.ends_with('/') {
        out.push('/');
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn make_url(
    scheme: String,
    username: String,
    password: Option<String>,
    host: Host,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
    cannot_be_a_base: bool,
) -> Url {
    Url {
        scheme,
        username,
        password,
        host,
        port,
        path,
        query,
        fragment,
        cannot_be_a_base,
    }
}

fn parse_opaque(scheme: String, rest: &str) -> Result<Url, ParseError> {
    let (path, fragment) = split_fragment(rest);
    Ok(make_url(
        scheme,
        String::new(),
        None,
        Host::Domain(String::new()),
        None,
        encode_component(path, opaque_keep),
        None,
        fragment.map(|f| encode_fragment(&f)),
        true,
    ))
}

fn parse_special(scheme: String, rest: &str) -> Result<Url, ParseError> {
    let mut normalized = rest.replace('\\', "/");
    if !normalized.starts_with("//") {
        normalized = format!("//{}", normalized.trim_start_matches('/'));
    }
    let after = &normalized[2..];
    let (before_frag, fragment) = split_fragment(after);
    let (before_query, query) = split_query(before_frag);
    let slash = before_query.find('/').unwrap_or(before_query.len());
    let authority = &before_query[..slash];
    let path_raw = if slash < before_query.len() {
        &before_query[slash..]
    } else {
        ""
    };
    let path = if path_raw.is_empty() {
        "/".to_string()
    } else {
        normalize_path(path_raw, true, false)
    };

    let (username, password, hostport) = parse_userinfo(authority)?;
    if hostport.is_empty() {
        return err("empty host");
    }
    let (host_raw, port) = parse_host_port(hostport)?;
    let host = parse_host(&host_raw)?;
    let special = is_special(&scheme);
    Ok(make_url(
        scheme,
        username,
        password,
        host,
        port,
        path,
        query.map(|q| encode_query(&q, special)),
        fragment.map(|f| encode_fragment(&f)),
        false,
    ))
}

fn parse_file(rest: &str) -> Result<Url, ParseError> {
    let normalized = rest.replace('\\', "/");
    let (host_raw, path_owned) = if let Some(after) = normalized.strip_prefix("//") {
        let end = after.find('/').unwrap_or(after.len());
        (after[..end].to_string(), after[end..].to_string())
    } else if normalized.starts_with('/') {
        (String::new(), normalized)
    } else {
        (String::new(), format!("/{normalized}"))
    };
    let (before_frag, fragment) = split_fragment(&path_owned);
    let (before_query, query) = split_query(before_frag);
    let mut normalized_path = before_query.to_string();
    let host = if host_raw.is_empty() || host_raw.eq_ignore_ascii_case("localhost") {
        Host::Domain(String::new())
    } else if host_raw.len() == 2
        && host_raw.as_bytes()[0].is_ascii_alphabetic()
        && host_raw.as_bytes()[1] == b':'
    {
        // A Windows drive letter is part of the path, not an authority host.
        let drive = format!("{}:", host_raw[..1].to_ascii_uppercase());
        if normalized_path.is_empty() {
            normalized_path = format!("/{drive}");
        } else {
            if !normalized_path.starts_with('/') {
                normalized_path.insert(0, '/');
            }
            normalized_path.insert_str(1, &format!("{drive}/"));
        }
        Host::Domain(String::new())
    } else {
        parse_host(&host_raw)?
    };
    let path = normalize_path(&normalized_path, false, true);
    Ok(make_url(
        "file".to_string(),
        String::new(),
        None,
        host,
        None,
        path,
        query.map(|q| encode_query(&q, false)),
        fragment.map(|f| encode_fragment(&f)),
        false,
    ))
}

fn parse_non_special(scheme: String, rest: &str) -> Result<Url, ParseError> {
    if rest.starts_with("//") {
        let after = &rest[2..];
        let (before_frag, fragment) = split_fragment(after);
        let (before_query, query) = split_query(before_frag);
        let slash = before_query.find('/').unwrap_or(before_query.len());
        let authority = &before_query[..slash];
        let path_raw = if slash < before_query.len() {
            &before_query[slash..]
        } else {
            ""
        };
        let (username, password, hostport) = parse_userinfo(authority)?;
        if hostport.is_empty() {
            return err("empty host");
        }
        let (host_raw, port) = parse_host_port(hostport)?;
        let host = parse_host(&host_raw)?;
        return Ok(make_url(
            scheme,
            username,
            password,
            host,
            port,
            normalize_path(path_raw, false, false),
            query.map(|q| encode_query(&q, false)),
            fragment.map(|f| encode_fragment(&f)),
            false,
        ));
    }
    if rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#') {
        let (before_frag, fragment) = split_fragment(rest);
        let (before_query, query) = split_query(before_frag);
        let path = if before_query.is_empty() {
            String::new()
        } else {
            normalize_path(before_query, false, false)
        };
        return Ok(make_url(
            scheme,
            String::new(),
            None,
            Host::Domain(String::new()),
            None,
            path,
            query.map(|q| encode_query(&q, false)),
            fragment.map(|f| encode_fragment(&f)),
            false,
        ));
    }
    parse_opaque(scheme, rest)
}

// ---------------------------------------------------------------------------
// Url
// ---------------------------------------------------------------------------

impl Url {
    pub fn parse(input: &str) -> Result<Url, ParseError> {
        let input = preprocess(input);
        if input.is_empty() {
            return err("empty URL");
        }
        let (scheme, rest) = parse_scheme(&input)?;
        match scheme.as_str() {
            "data" | "about" => parse_opaque(scheme, rest),
            "file" => parse_file(rest),
            _ if is_special(&scheme) => parse_special(scheme, rest),
            _ => parse_non_special(scheme, rest),
        }
    }

    pub fn default_port(&self) -> Option<u16> {
        default_port_for(&self.scheme)
    }

    pub fn port_or_default(&self) -> Option<u16> {
        self.port.or_else(|| self.default_port())
    }

    pub fn host_str(&self) -> String {
        self.host.as_str()
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// Serialized tuple origin, or `"null"` for opaque origins.
    pub fn origin(&self) -> String {
        if self.cannot_be_a_base || !is_tuple_origin(&self.scheme) {
            return "null".into();
        }
        let mut s = format!("{}://{}", self.scheme, self.host.as_str());
        let default = self.default_port();
        if let Some(p) = self.port {
            if Some(p) != default {
                s.push(':');
                s.push_str(&p.to_string());
            }
        }
        s
    }

    pub fn is_secure(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    /// Resolve a possibly relative reference against this base URL.
    pub fn join(&self, reference: &str) -> Result<Url, ParseError> {
        let reference = preprocess(reference);
        if reference.is_empty() {
            let mut u = self.clone();
            u.fragment = None;
            return Ok(u);
        }
        if self.cannot_be_a_base {
            return err("cannot resolve reference against non-base URL");
        }
        if reference.starts_with('#') {
            let mut u = self.clone();
            u.fragment = Some(encode_fragment(&reference[1..]));
            return Ok(u);
        }
        if parse_scheme(&reference).is_ok() {
            return Url::parse(&reference);
        }
        let special = is_special(&self.scheme);
        let scheme_prefix = if special {
            reference.replace('\\', "/")
        } else {
            reference.clone()
        };
        if scheme_prefix.starts_with("//") {
            return Url::parse(&format!("{}:{scheme_prefix}", self.scheme));
        }
        let reference = scheme_prefix.as_str();

        let (before_frag, fragment) = split_fragment(reference);
        let (before_query, query) = match before_frag.find('?') {
            Some(i) => (
                &before_frag[..i],
                Some(encode_query(&before_frag[i + 1..], special)),
            ),
            None => (before_frag, self.query.clone()),
        };
        let path = if before_query.is_empty() && query.is_some() {
            self.path.clone()
        } else if before_query.starts_with('/') {
            normalize_path(before_query, special, false)
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(i) => &self.path[..i + 1],
                None => "/",
            };
            normalize_path(&format!("{base_dir}{before_query}"), special, false)
        };
        Ok(make_url(
            self.scheme.clone(),
            self.username.clone(),
            self.password.clone(),
            self.host.clone(),
            self.port,
            path,
            query,
            fragment.map(|f| encode_fragment(&f)),
            false,
        ))
    }

    pub fn set_query(&mut self, query: Option<String>) {
        self.query = query;
    }

    pub fn set_fragment(&mut self, fragment: Option<String>) {
        self.fragment = fragment.map(|f| encode_fragment(&f));
    }

    pub fn query_pairs(&self) -> Vec<(String, String)> {
        self.query
            .as_ref()
            .map(|q| {
                q.split('&')
                    .filter(|p| !p.is_empty())
                    .map(|p| {
                        let mut it = p.splitn(2, '=');
                        let k = percent_decode_str(it.next().unwrap_or(""));
                        let v = percent_decode_str(it.next().unwrap_or(""));
                        (k, v)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn to_string(&self) -> String {
        if self.cannot_be_a_base {
            return format!("{}:{}", self.scheme, self.path);
        }
        let special = is_special(&self.scheme);
        let host = self.host.as_str();
        let mut s = String::new();
        if special || !host.is_empty() {
            s.push_str(&self.scheme);
            s.push_str("://");
            if !self.username.is_empty() || self.password.is_some() {
                s.push_str(&encode_userinfo(&self.username));
                if let Some(p) = &self.password {
                    s.push(':');
                    s.push_str(&encode_userinfo(p));
                }
                s.push('@');
            }
            s.push_str(&host);
            if let Some(p) = self.port {
                if !special || Some(p) != default_port_for(&self.scheme) {
                    s.push(':');
                    s.push_str(&p.to_string());
                }
            }
        } else {
            s.push_str(&self.scheme);
            s.push(':');
        }
        if !self.path.is_empty() {
            if !self.path.starts_with('/') && (special || !host.is_empty()) {
                s.push('/');
            }
            s.push_str(&self.path);
        } else if special {
            s.push('/');
        }
        if let Some(q) = &self.query {
            s.push('?');
            s.push_str(q);
        }
        if let Some(f) = &self.fragment {
            s.push('#');
            s.push_str(f);
        }
        s
    }

    pub fn as_str(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string())
    }
}

impl std::str::FromStr for Url {
    type Err = ParseError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Url::parse(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute() {
        let u = Url::parse("https://User:pass@Example.COM:8443/a/b?q=1#frag").unwrap();
        assert_eq!(u.scheme, "https");
        assert_eq!(u.username, "User");
        assert_eq!(u.password.as_deref(), Some("pass"));
        assert_eq!(u.host_str(), "example.com");
        assert_eq!(u.port, Some(8443));
        assert_eq!(u.path, "/a/b");
        assert_eq!(u.query.as_deref(), Some("q=1"));
        assert_eq!(u.fragment.as_deref(), Some("frag"));
        assert_eq!(u.origin(), "https://example.com:8443");
    }

    #[test]
    fn relative() {
        let base = Url::parse("https://example.com/dir/page.html").unwrap();
        assert_eq!(base.join("other.html").unwrap().path, "/dir/other.html");
        assert_eq!(base.join("/root").unwrap().path, "/root");
        assert_eq!(base.join("//cdn.test/x").unwrap().host_str(), "cdn.test");
        assert_eq!(base.join("../up").unwrap().path, "/up");
        assert_eq!(base.join("#top").unwrap().fragment.as_deref(), Some("top"));
    }

    #[test]
    fn encoded() {
        assert_eq!(percent_decode_str("%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82"), "привет");
        assert_eq!(percent_encode("a b&c"), "a%20b%26c");
    }

    #[test]
    fn ipv6() {
        let u = Url::parse("http://[::1]:8080/x").unwrap();
        assert_eq!(u.host_str(), "[::1]");
        assert_eq!(u.port, Some(8080));
        assert_eq!(u.to_string(), "http://[::1]:8080/x");
    }

    #[test]
    fn punycode_roundtrip() {
        assert_eq!(punycode_encode("bücher"), "bcher-kva");
        assert_eq!(punycode_decode("bcher-kva").as_deref(), Some("bücher"));
        assert_eq!(domain_to_ascii("bücher.example").unwrap(), "xn--bcher-kva.example");
        assert_eq!(domain_to_unicode("xn--bcher-kva.example").unwrap(), "bücher.example");
    }
}
