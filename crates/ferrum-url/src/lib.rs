//! URL parser and resolver, written from scratch.
//!
//! Supports http, https, ws, wss, file, data and about URLs. No external
//! dependencies. IDNA/punycode is intentionally out of scope for 0.1.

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
    /// True for `http://example.com` (path serialized as empty).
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

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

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

pub fn percent_encode(input: &str) -> String {
    percent_encode_bytes(input.as_bytes(), |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~')
    })
}

impl Url {
    pub fn parse(input: &str) -> Result<Url, ParseError> {
        let input = input.trim();
        if input.is_empty() {
            return err("empty URL");
        }
        if let Some(data) = input.strip_prefix("data:") {
            return Ok(Url {
                scheme: "data".into(),
                username: String::new(),
                password: None,
                host: Host::Domain(String::new()),
                port: None,
                path: data.to_string(),
                query: None,
                fragment: None,
                cannot_be_a_base: true,
            });
        }
        if let Some(rest) = input.strip_prefix("about:") {
            return Ok(Url {
                scheme: "about".into(),
                username: String::new(),
                password: None,
                host: Host::Domain(String::new()),
                port: None,
                path: rest.to_string(),
                query: None,
                fragment: None,
                cannot_be_a_base: true,
            });
        }

        let (scheme, rest) = match input.find(':') {
            Some(i) if i > 0 && input[..i].bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')) => {
                (input[..i].to_ascii_lowercase(), &input[i + 1..])
            }
            _ => return err(format!("missing scheme in {input:?}")),
        };

        if scheme == "file" {
            let mut path = rest.strip_prefix("//").unwrap_or(rest).to_string();
            if !path.starts_with('/') {
                path.insert(0, '/');
            }
            let (path, fragment) = split_fragment(&path);
            return Ok(Url {
                scheme,
                username: String::new(),
                password: None,
                host: Host::Domain(String::new()),
                port: None,
                path: path.to_string(),
                query: None,
                fragment,
                cannot_be_a_base: false,
            });
        }

        let rest = rest.strip_prefix("//").ok_or_else(|| ParseError("expected //".into()))?;
        let (before_frag, fragment) = split_fragment(rest);
        let (before_query, query) = match before_frag.find('?') {
            Some(i) => (&before_frag[..i], Some(before_frag[i + 1..].to_string())),
            None => (before_frag, None),
        };
        let slash = before_query.find('/').unwrap_or(before_query.len());
        let authority = &before_query[..slash];
        let mut path = if slash < before_query.len() {
            before_query[slash..].to_string()
        } else {
            String::new()
        };
        if path.is_empty() {
            path = "/".into();
        }

        let (username, password, hostport) = match authority.rfind('@') {
            Some(i) => {
                let u = &authority[..i];
                let (username, password) = match u.find(':') {
                    Some(j) => (
                        percent_decode_str(&u[..j]),
                        Some(percent_decode_str(&u[j + 1..])),
                    ),
                    None => (percent_decode_str(u), None),
                };
                (username, password, &authority[i + 1..])
            }
            None => (String::new(), None, authority),
        };

        let (host_raw, port) = parse_host_port(hostport, &scheme)?;
        let host = parse_host(&host_raw)?;

        Ok(Url {
            scheme,
            username,
            password,
            host,
            port,
            path,
            query,
            fragment,
            cannot_be_a_base: false,
        })
    }

    pub fn default_port(&self) -> Option<u16> {
        match self.scheme.as_str() {
            "http" | "ws" => Some(80),
            "https" | "wss" => Some(443),
            _ => None,
        }
    }

    pub fn port_or_default(&self) -> Option<u16> {
        self.port.or_else(|| self.default_port())
    }

    pub fn host_str(&self) -> String {
        self.host.as_str()
    }

    pub fn origin(&self) -> String {
        if self.cannot_be_a_base {
            return "null".into();
        }
        match self.port_or_default() {
            Some(p) => format!("{}://{}:{}", self.scheme, self.host.as_str(), p),
            None => format!("{}://{}", self.scheme, self.host.as_str()),
        }
    }

    pub fn is_secure(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    /// Resolve a possibly relative reference against this base URL.
    pub fn join(&self, reference: &str) -> Result<Url, ParseError> {
        let reference = reference.trim();
        if reference.is_empty() {
            let mut u = self.clone();
            u.fragment = None;
            return Ok(u);
        }
        if reference.starts_with('#') {
            let mut u = self.clone();
            u.fragment = Some(reference[1..].to_string());
            return Ok(u);
        }
        if reference.starts_with("//") {
            return Url::parse(&format!("{}:{reference}", self.scheme));
        }
        if let Ok(u) = Url::parse(reference) {
            if reference.contains("://") || reference.starts_with("//") || reference.starts_with("data:") || reference.starts_with("about:") {
                return Ok(u);
            }
            return Ok(u);
        }
        if self.cannot_be_a_base {
            return err("cannot resolve reference against non-base URL");
        }
        let (before_frag, fragment) = split_fragment(reference);
        let (before_query, query) = match before_frag.find('?') {
            Some(i) => (&before_frag[..i], Some(before_frag[i + 1..].to_string())),
            None => (before_frag, self.query.clone()),
        };
        let path = if before_query.starts_with('/') {
            normalize_path(before_query)
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(i) => &self.path[..i + 1],
                None => "/",
            };
            normalize_path(&format!("{base_dir}{before_query}"))
        };
        Ok(Url {
            scheme: self.scheme.clone(),
            username: self.username.clone(),
            password: self.password.clone(),
            host: self.host.clone(),
            port: self.port,
            path,
            query,
            fragment,
            cannot_be_a_base: false,
        })
    }

    pub fn set_query(&mut self, query: Option<String>) {
        self.query = query;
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
        let mut s = format!("{}://", self.scheme);
        if !self.username.is_empty() || self.password.is_some() {
            s.push_str(&percent_encode(&self.username));
            if let Some(p) = &self.password {
                s.push(':');
                s.push_str(&percent_encode(p));
            }
            s.push('@');
        }
        s.push_str(&self.host.as_str());
        if let Some(p) = self.port {
            if Some(p) != self.default_port() {
                s.push(':');
                s.push_str(&p.to_string());
            }
        }
        if self.cannot_be_a_base {
            return format!("{}:{}", self.scheme, self.path);
        }
        if self.path.is_empty() {
            s.push('/');
        } else if self.path.starts_with('/') {
            s.push_str(&self.path);
        } else {
            s.push('/');
            s.push_str(&self.path);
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

fn split_fragment(s: &str) -> (&str, Option<String>) {
    match s.find('#') {
        Some(i) => (&s[..i], Some(s[i + 1..].to_string())),
        None => (s, None),
    }
}

fn parse_host_port(hostport: &str, scheme: &str) -> Result<(String, Option<u16>), ParseError> {
    if hostport.is_empty() {
        return err("empty host");
    }
    if hostport.starts_with('[') {
        let end = hostport.find(']').ok_or_else(|| ParseError("unterminated IPv6".into()))?;
        let host = hostport[1..end].to_string();
        let port = if hostport.len() > end + 1 {
            let rest = &hostport[end + 1..];
            let p = rest.strip_prefix(':').ok_or_else(|| ParseError("bad port".into()))?;
            Some(p.parse::<u16>().map_err(|_| ParseError("bad port".into()))?)
        } else {
            None
        };
        return Ok((host, port));
    }
    if let Some(i) = hostport.rfind(':') {
        if hostport[i + 1..].bytes().all(|c| c.is_ascii_digit()) {
            let host = hostport[..i].to_string();
            let port = hostport[i + 1..].parse::<u16>().map_err(|_| ParseError("bad port".into()))?;
            return Ok((host, Some(port)));
        }
    }
    let _ = scheme;
    Ok((hostport.to_ascii_lowercase(), None))
}

fn parse_host(raw: &str) -> Result<Host, ParseError> {
    if let Ok(v) = raw.parse::<Ipv4Addr>() {
        return Ok(Host::Ipv4(v));
    }
    if let Ok(v) = raw.parse::<Ipv6Addr>() {
        return Ok(Host::Ipv6(v));
    }
    if raw.is_empty() || raw.bytes().any(|c| c.is_ascii_whitespace() || c == b'/' || c == b'?' || c == b'#') {
        return err("invalid host");
    }
    Ok(Host::Domain(raw.to_ascii_lowercase()))
}

fn normalize_path(path: &str) -> String {
    let leading = path.starts_with('/');
    let trailing = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut segs: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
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
}
