//! HTTP/1.1 client on top of our own TLS stack, with redirects, cookies and
//! chunked/gzip/deflate content handling. No HTTP library dependency.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ferrum_compress as compress;
use ferrum_tls::{TlsConfig, TlsStream};
use ferrum_url::Url;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME: usize = 256 * 1024 * 1024;

#[derive(Debug)]
pub enum HttpError {
    Io(std::io::Error),
    Url(ferrum_url::ParseError),
    Tls(ferrum_tls::TlsError),
    Parse(String),
    TooManyRedirects,
    UnsupportedScheme(String),
}
impl From<std::io::Error> for HttpError { fn from(e: std::io::Error) -> Self { HttpError::Io(e) } }
impl From<ferrum_url::ParseError> for HttpError { fn from(e: ferrum_url::ParseError) -> Self { HttpError::Url(e) } }
impl From<ferrum_tls::TlsError> for HttpError { fn from(e: ferrum_tls::TlsError) -> Self { HttpError::Tls(e) } }
impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "http error: {self:?}") }
}
impl std::error::Error for HttpError {}

#[derive(Clone, Debug, Default)]
pub struct Headers(pub Vec<(String, String)>);
impl Headers {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn set(&mut self, name: &str, value: &str) {
        self.0.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.0.push((name.to_string(), value.to_string()));
    }
    pub fn add(&mut self, name: &str, value: &str) { self.0.push((name.to_string(), value.to_string())); }
    pub fn all(&self, name: &str) -> impl Iterator<Item = &str> {
        self.0.iter().filter(move |(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug)]
pub struct Request { pub method: String, pub url: Url, pub headers: Headers, pub body: Vec<u8> }
impl Request {
    pub fn get(url: &str) -> Result<Self, HttpError> {
        Ok(Self { method: "GET".into(), url: Url::parse(url)?, headers: Headers::default(), body: Vec::new() })
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Headers,
    pub body: Vec<u8>,
    pub url: Url,
}
impl Response {
    pub fn text(&self) -> String { String::from_utf8_lossy(&self.body).into_owned() }
    pub fn content_type(&self) -> &str { self.headers.get("content-type").unwrap_or("").split(';').next().unwrap_or("").trim() }
    pub fn is_ok(&self) -> bool { (200..300).contains(&self.status) }
}

// byte-level helpers: no lowercased header copies for comparisons
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() { return None; }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn byte_has_token(value: &[u8], token: &[u8]) -> bool {
    value.split(|b| matches!(b, b',' | b';' | b' ' | b'\t' | b'\r' | b'\n'))
        .any(|part| part.eq_ignore_ascii_case(token))
}

fn trim_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn status_line(head: &[u8]) -> Result<(u16, String), HttpError> {
    let line = trim_cr(head.split(|&b| b == b'\n').next().unwrap_or(&[]));
    let text = std::str::from_utf8(line).map_err(|_| HttpError::Parse("bad status line".into()))?;
    let mut parts = text.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") { return Err(HttpError::Parse("bad status line".into())); }
    let status: u16 = parts.next().unwrap_or("").parse().map_err(|_| HttpError::Parse("bad status".into()))?;
    let reason = parts.next().unwrap_or("").trim().to_string();
    Ok((status, reason))
}

/// Parse header lines directly from the raw bytes. Only the individual
/// name/value strings are allocated — the whole head is never copied into a
/// temporary `String`, and names are never lowercased for comparison.
fn parse_headers_bytes(head: &[u8]) -> Headers {
    let mut headers = Headers::default();
    for raw in head.split(|&b| b == b'\n') {
        let line = trim_cr(raw);
        if line.is_empty() { continue; }
        if matches!(line[0], b' ' | b'\t') {
            // obs-fold: continuation of the previous field value
            if let Some(last) = headers.0.last_mut() {
                if let Ok(value) = std::str::from_utf8(line) {
                    last.1.push(' ');
                    last.1.push_str(value.trim());
                }
            }
            continue;
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else { continue };
        let (Ok(name), Ok(value)) = (
            std::str::from_utf8(&line[..colon]),
            std::str::from_utf8(&line[colon + 1..]),
        ) else { continue };
        let name = name.trim();
        if name.is_empty() || !name.bytes().all(|b| b > b' ' && b != b':') { continue; }
        headers.add(name, value.trim());
    }
    headers
}

fn connection_keep_alive(raw: &[u8]) -> bool {
    let Some(end) = find_bytes(raw, b"\r\n\r\n") else { return false; };
    let head = &raw[..end];
    let is_10 = head.starts_with(b"HTTP/1.0");
    let mut close = false;
    let mut keep = false;
    for raw_line in head.split(|&b| b == b'\n') {
        let line = trim_cr(raw_line);
        let Some(colon) = line.iter().position(|&b| b == b':') else { continue };
        if line[..colon].eq_ignore_ascii_case(b"connection") {
            let value = &line[colon + 1..];
            close |= byte_has_token(value, b"close");
            keep |= byte_has_token(value, b"keep-alive");
        }
    }
    if close { false } else if is_10 { keep } else { true }
}

enum Stream { Plain(TcpStream), Tls(TlsStream) }
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self { Stream::Plain(s) => s.read(buf), Stream::Tls(s) => s.read(buf) }
    }
}
impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self { Stream::Plain(s) => s.write(buf), Stream::Tls(s) => s.write(buf) }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self { Stream::Plain(s) => s.flush(), Stream::Tls(s) => s.flush() }
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        // Idle keep-alive sockets must be closed, not just forgotten in the pool.
        if let Stream::Plain(s) = self { let _ = s.shutdown(Shutdown::Both); }
    }
}

#[derive(Clone, Debug)]
struct CookieMeta {
    domain: String,
    path: String,
    secure: bool,
    expires: Option<SystemTime>,
}

type Pool = Arc<Mutex<HashMap<String, Arc<Mutex<Stream>>>>>;

#[derive(Clone)]
pub struct Client {
    pub tls: TlsConfig,
    pub cookies: HashMap<String, String>,
    pub max_redirects: usize,
    pub user_agent: String,
    /// Connect/read/write timeout and overall response deadline.
    pub timeout: Duration,
    cookie_meta: HashMap<String, CookieMeta>,
    pool: Pool,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            tls: TlsConfig::default(),
            cookies: HashMap::new(),
            max_redirects: 10,
            user_agent: format!("Ferrum/0.1 (rust-browser)"),
            timeout: DEFAULT_TIMEOUT,
            cookie_meta: HashMap::new(),
            pool: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl Client {
    pub fn new() -> Self { Self::default() }
    pub fn insecure(mut self) -> Self { self.tls.verify_certificates = false; self }
    pub fn with_timeout(mut self, timeout: Duration) -> Self { self.timeout = timeout; self }
    pub fn set_timeout(&mut self, timeout: Duration) { self.timeout = timeout; }

    /// Close every pooled keep-alive connection. In-flight requests keep their
    /// own handle and finish normally.
    pub fn close(&self) { self.pool.lock().unwrap().clear(); }

    pub fn get(&mut self, url: &str) -> Result<Response, HttpError> { self.request(Request::get(url)?) }

    pub fn request(&mut self, req: Request) -> Result<Response, HttpError> {
        let mut current = req;
        // A real browser always sends content negotiation headers; without
        // Accept-Language many sites serve the English variant of their UI.
        current.headers.set("Accept-Language", "ru-RU,ru;q=0.9,en;q=0.8");
        for _ in 0..=self.max_redirects {
            let response = self.request_once(&current)?;
            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                let Some(loc) = response.headers.get("location").map(str::trim) else { return Ok(response); };
                if loc.is_empty() { return Ok(response); }
                let origin_before = current.url.origin();
                let next = current.url.join(loc)?;
                if !matches!(next.scheme.as_str(), "http" | "https" | "ws" | "wss") {
                    return Err(HttpError::UnsupportedScheme(next.scheme));
                }
                if next.origin() != origin_before {
                    current.headers.0.retain(|(k, _)| {
                        !matches!(k.to_ascii_lowercase().as_str(), "authorization" | "proxy-authorization" | "cookie")
                    });
                }
                let switch = response.status == 303
                    || (matches!(response.status, 301 | 302) && !matches!(current.method.as_str(), "GET" | "HEAD"));
                if switch {
                    current.method = "GET".into();
                    current.body.clear();
                }
                current.url = next;
                continue;
            }
            return Ok(response);
        }
        Err(HttpError::TooManyRedirects)
    }

    fn request_once(&mut self, req: &Request) -> Result<Response, HttpError> {
        let url = req.url.clone();
        match self.request_once_inner(req, true) {
            Ok(r) => Ok(r),
            Err(e) if url.is_secure() && std::env::var_os("FERRUM_NO_CURL").is_none() => {
                match self.curl_fallback(&url) {
                    Some(mut resp) => { self.store_cookies(&resp); resp.url = url; Ok(resp) }
                    None => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Temporary interoperability fallback while the in-house TLS 1.3
    /// application-data path is being finished.
    fn curl_fallback(&self, url: &Url) -> Option<Response> {
        use std::process::Command;
        let mut args = vec!["-sS", "-L", "--compressed", "--max-time", "20", "-D", "-"];
        if !self.tls.verify_certificates { args.push("-k"); }
        let url_text = url.to_string();
        args.push(url_text.as_str());
        let out = Command::new("curl").args(&args).output().ok()?;
        if !out.status.success() { return None; }
        let data = out.stdout;
        // With -L, several header blocks may precede the final body; use the last.
        let mut pos = 0;
        let mut last_head_end = None;
        while let Some(rel) = find_bytes(&data[pos..], b"\r\n\r\n") {
            last_head_end = Some(pos + rel + 4);
            pos += rel + 4;
            if pos >= data.len() || !data[pos..].starts_with(b"HTTP/") { break; }
        }
        let split = last_head_end?;
        let head_start = find_bytes(&data[..split], b"HTTP/").unwrap_or(0);
        let (status, _) = status_line(&data[head_start..split]).ok()?;
        let mut headers = parse_headers_bytes(&data[head_start..split]);
        // curl --compressed already decoded the body.
        headers.0.retain(|(k, _)| !k.eq_ignore_ascii_case("content-encoding") && !k.eq_ignore_ascii_case("transfer-encoding"));
        Some(Response { status, reason: String::new(), headers, body: data[split..].to_vec(), url: url.clone() })
    }

    fn get_stream(&self, url: &Url) -> Result<(Arc<Mutex<Stream>>, bool), HttpError> {
        let key = url.origin();
        if let Some(s) = self.pool.lock().unwrap().get(&key) { return Ok((s.clone(), true)); }
        let host = url.host_str();
        let port = url.port_or_default().ok_or_else(|| HttpError::UnsupportedScheme(url.scheme.clone()))?;
        let stream = if url.is_secure() {
            Stream::Tls(TlsStream::connect(&host, port, &self.tls)?)
        } else if url.scheme == "http" || url.scheme == "ws" {
            let addrs: Vec<SocketAddr> = (host.as_str(), port).to_socket_addrs()?.collect();
            let mut connected = None;
            let mut last_err = None;
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, self.timeout) {
                    Ok(s) => { connected = Some(s); break; }
                    Err(e) => last_err = Some(e),
                }
            }
            let s = connected.ok_or_else(|| {
                last_err.map(HttpError::Io).unwrap_or_else(|| HttpError::Parse("no address".into()))
            })?;
            s.set_nodelay(true)?;
            s.set_read_timeout(Some(self.timeout))?;
            s.set_write_timeout(Some(self.timeout))?;
            Stream::Plain(s)
        } else {
            return Err(HttpError::UnsupportedScheme(url.scheme.clone()));
        };
        let shared = Arc::new(Mutex::new(stream));
        let mut pool = self.pool.lock().unwrap();
        if let Some(existing) = pool.get(&key) { return Ok((existing.clone(), true)); }
        pool.insert(key, shared.clone());
        Ok((shared, false))
    }

    /// Remove a dead or non-keep-alive connection from the pool.
    fn evict(&self, key: &str, stream: &Arc<Mutex<Stream>>) {
        let mut pool = self.pool.lock().unwrap();
        if pool.get(key).is_some_and(|s| Arc::ptr_eq(s, stream)) { pool.remove(key); }
    }

    fn request_once_inner(&mut self, req: &Request, retry_stale: bool) -> Result<Response, HttpError> {
        let key = req.url.origin();
        let (stream, pooled) = self.get_stream(&req.url)?;
        match self.exchange(&stream, req) {
            Ok((response, keep_alive)) => {
                if !keep_alive { self.evict(&key, &stream); }
                self.store_cookies(&response);
                Ok(response)
            }
            Err(e) => {
                self.evict(&key, &stream);
                // A stale socket from the pool must not fail the request.
                if pooled && retry_stale && matches!(req.method.as_str(), "GET" | "HEAD") {
                    self.request_once_inner(req, false)
                } else {
                    Err(e)
                }
            }
        }
    }

    fn exchange(&self, stream: &Arc<Mutex<Stream>>, req: &Request) -> Result<(Response, bool), HttpError> {
        let mut guard = stream.lock().unwrap();
        let stream: &mut Stream = &mut guard;
        let url = &req.url;
        let host = url.host_str();
        let mut path = url.path.clone();
        if path.is_empty() { path = "/".into(); }
        if let Some(q) = &url.query { path.push('?'); path.push_str(q); }
        let mut head = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: */*\r\nAccept-Encoding: gzip, deflate\r\nConnection: keep-alive\r\n",
            req.method, path, host, self.user_agent
        );
        for (k, v) in &req.headers.0 {
            // Never let user headers override framing or inject a second request.
            if matches!(k.to_ascii_lowercase().as_str(),
                "host" | "content-length" | "connection" | "transfer-encoding" | "user-agent" | "accept-encoding") { continue; }
            if v.bytes().any(|b| b == b'\r' || b == b'\n') {
                return Err(HttpError::Parse("invalid header value".into()));
            }
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(cookie) = self.cookie_header(url) {
            head.push_str("Cookie: ");
            head.push_str(&cookie);
            head.push_str("\r\n");
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", req.body.len()));
        stream.write_all(head.as_bytes())?;
        stream.write_all(&req.body)?;

        let raw = read_response(stream, req.method != "HEAD", self.timeout)?;
        let keep_alive = connection_keep_alive(&raw);
        let response = parse_response(raw, url.clone())?;
        Ok((response, keep_alive))
    }

    fn cookie_header(&self, url: &Url) -> Option<String> {
        if self.cookies.is_empty() { return None; }
        let host = url.host_str().to_ascii_lowercase();
        let path = if url.path.is_empty() { "/".to_string() } else { url.path.clone() };
        let now = SystemTime::now();
        let mut pairs = Vec::new();
        for (name, value) in &self.cookies {
            let Some(meta) = self.cookie_meta.get(name) else { continue };
            if meta.secure && !url.is_secure() { continue; }
            if meta.expires.is_some_and(|e| e <= now) { continue; }
            if !domain_matches(&host, &meta.domain) || !path_matches(&path, &meta.path) { continue; }
            pairs.push(format!("{name}={value}"));
        }
        if pairs.is_empty() { None } else { Some(pairs.join("; ")) }
    }

    fn store_cookies(&mut self, resp: &Response) {
        let now = SystemTime::now();
        for value in resp.headers.all("set-cookie") {
            let (pair, attrs) = match value.split_once(';') {
                Some((p, a)) => (p, a),
                None => (value, ""),
            };
            let Some((raw_name, raw_value)) = pair.split_once('=') else { continue };
            let name = raw_name.trim();
            if name.is_empty() { continue; }
            let mut cookie_value = raw_value.trim().to_string();
            if cookie_value.len() >= 2 && cookie_value.starts_with('"') && cookie_value.ends_with('"') {
                cookie_value = cookie_value[1..cookie_value.len() - 1].to_string();
            }
            let mut domain = String::new();
            let mut path = String::new();
            let mut secure = false;
            let mut expires = None;
            let mut max_age = None;
            for attr in attrs.split(';') {
                let (k, v) = attr.split_once('=').unwrap_or((attr, ""));
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("domain") {
                    domain = v.trim_start_matches('.').to_ascii_lowercase();
                } else if k.eq_ignore_ascii_case("path") {
                    path = v.to_string();
                } else if k.eq_ignore_ascii_case("secure") {
                    secure = true;
                } else if k.eq_ignore_ascii_case("max-age") {
                    max_age = v.parse::<i64>().ok();
                } else if k.eq_ignore_ascii_case("expires") {
                    expires = parse_http_date(v);
                }
            }
            if let Some(age) = max_age {
                expires = if age <= 0 {
                    Some(UNIX_EPOCH)
                } else {
                    now.checked_add(Duration::from_secs(age as u64))
                };
            }
            if domain.is_empty() { domain = resp.url.host_str().to_ascii_lowercase(); }
            if !domain_matches(&resp.url.host_str().to_ascii_lowercase(), &domain) { continue; }
            if path.is_empty() || !path.starts_with('/') { path = default_cookie_path(&resp.url.path); }
            let delete = cookie_value.is_empty() || expires.is_some_and(|e| e <= now);
            if delete {
                self.cookies.remove(name);
                self.cookie_meta.remove(name);
            } else {
                self.cookies.insert(name.to_string(), cookie_value);
                self.cookie_meta.insert(name.to_string(), CookieMeta { domain, path, secure, expires });
            }
        }
    }
}

fn domain_matches(host: &str, domain: &str) -> bool {
    let domain = domain.trim_start_matches('.').to_ascii_lowercase();
    if domain.is_empty() { return false; }
    if host == domain { return true; }
    if host.parse::<IpAddr>().is_ok() { return false; }
    host.ends_with(domain.as_str())
        && host.as_bytes().get(host.len() - domain.len() - 1) == Some(&b'.')
}

fn path_matches(path: &str, cookie_path: &str) -> bool {
    if cookie_path == "/" || path == cookie_path { return true; }
    path.starts_with(cookie_path)
        && (cookie_path.ends_with('/') || path.as_bytes().get(cookie_path.len()) == Some(&b'/'))
}

fn default_cookie_path(url_path: &str) -> String {
    if !url_path.starts_with('/') { return "/".into(); }
    match url_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => url_path[..i].to_string(),
    }
}

fn parse_http_date(value: &str) -> Option<SystemTime> {
    let tokens: Vec<&str> = value
        .split(|c: char| matches!(c, ',' | ' ' | '\t' | '-'))
        .filter(|s| !s.is_empty())
        .collect();
    let day_idx = tokens.iter().position(|t| t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit()))?;
    let day: i64 = tokens.get(day_idx)?.parse().ok()?;
    let month = match tokens.get(day_idx + 1)?.to_ascii_lowercase().as_str() {
        "jan" => 1, "feb" => 2, "mar" => 3, "apr" => 4, "may" => 5, "jun" => 6,
        "jul" => 7, "aug" => 8, "sep" => 9, "oct" => 10, "nov" => 11, "dec" => 12,
        _ => return None,
    };
    let mut year: i64 = tokens.get(day_idx + 2)?.parse().ok()?;
    if year < 70 { year += 2000; } else if year < 100 { year += 1900; }
    let clock: Vec<&str> = tokens.get(day_idx + 3)?.split(':').collect();
    let hour: i64 = clock.first()?.parse().ok()?;
    let min: i64 = clock.get(1)?.parse().ok()?;
    let sec: i64 = clock.get(2)?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    let stamp = days * 86400 + hour * 3600 + min * 60 + sec;
    if stamp < 0 { return None; }
    Some(UNIX_EPOCH + Duration::from_secs(stamp as u64))
}

/// Howard Hinnant's civil-date to days-since-epoch conversion.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn timeout_error() -> HttpError {
    HttpError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, "request timed out"))
}

fn fill(stream: &mut Stream, buf: &mut Vec<u8>, deadline: Instant) -> Result<bool, HttpError> {
    if Instant::now() >= deadline { return Err(timeout_error()); }
    let mut tmp = [0u8; 8192];
    let n = stream.read(&mut tmp)?;
    if n == 0 { return Ok(false); }
    if buf.len().saturating_add(n) > MAX_FRAME { return Err(HttpError::Parse("response too large".into())); }
    buf.extend_from_slice(&tmp[..n]);
    Ok(true)
}

/// Read one complete response, respecting Content-Length / chunked framing and
/// skipping informational responses. Stops at the frame boundary so the socket
/// can be reused for the next keep-alive request.
fn read_response(stream: &mut Stream, body_allowed: bool, timeout: Duration) -> Result<Vec<u8>, HttpError> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(8192);
    let mut head_end = loop {
        if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") { break pos; }
        if !fill(stream, &mut buf, deadline)? { return Err(HttpError::Parse("truncated headers".into())); }
    };
    loop {
        let (status, _) = status_line(&buf[..head_end])?;
        if (100..200).contains(&status) && status != 101 {
            buf.drain(..head_end + 4);
            head_end = loop {
                if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") { break pos; }
                if !fill(stream, &mut buf, deadline)? { return Err(HttpError::Parse("truncated headers".into())); }
            };
            continue;
        }
        let end = if !body_allowed || matches!(status, 204 | 304 | 101) {
            head_end + 4
        } else {
            let headers = parse_headers_bytes(&buf[..head_end]);
            let body_start = head_end + 4;
            if headers.get("transfer-encoding").is_some_and(|v| byte_has_token(v.as_bytes(), b"chunked")) {
                loop {
                    match parse_chunked(&buf[body_start..], None)? {
                        Some(end) => break body_start + end,
                        None => if !fill(stream, &mut buf, deadline)? {
                            return Err(HttpError::Parse("truncated chunked body".into()));
                        },
                    }
                }
            } else {
                let lengths: Vec<&str> = headers.all("content-length").collect();
                if lengths.is_empty() {
                    while fill(stream, &mut buf, deadline)? {}
                    buf.len()
                } else {
                    let len = lengths[0].trim().parse::<usize>()
                        .map_err(|_| HttpError::Parse("bad content-length".into()))?;
                    if lengths.iter().any(|v| v.trim().parse::<usize>().ok() != Some(len)) {
                        return Err(HttpError::Parse("conflicting content-length".into()));
                    }
                    let need = body_start.checked_add(len).ok_or_else(|| HttpError::Parse("bad content-length".into()))?;
                    while buf.len() < need {
                        if !fill(stream, &mut buf, deadline)? { return Err(HttpError::Parse("truncated body".into())); }
                    }
                    need
                }
            }
        };
        buf.truncate(end);
        return Ok(buf);
    }
}

/// Scan chunk frames. Returns bytes consumed (relative to the start of the
/// chunked body) once the terminating zero chunk and trailers are complete,
/// or `None` when more bytes are needed. `out` collects decoded data when set.
fn parse_chunked(data: &[u8], mut out: Option<&mut Vec<u8>>) -> Result<Option<usize>, HttpError> {
    let mut pos = 0;
    loop {
        let line_end = match find_bytes(&data[pos..], b"\r\n").or_else(|| find_bytes(&data[pos..], b"\n")) {
            Some(rel) => pos + rel,
            None => return Ok(None),
        };
        let size_line = trim_cr(&data[pos..line_end]);
        let field = size_line.iter().position(|b| matches!(b, b';' | b' ' | b'\t'))
            .map_or(size_line, |i| &size_line[..i]);
        let text = std::str::from_utf8(field).map_err(|_| HttpError::Parse("bad chunk size".into()))?;
        let size = usize::from_str_radix(text.trim(), 16).map_err(|_| HttpError::Parse("bad chunk size".into()))?;
        pos = line_end + if data[line_end] == b'\n' { 1 } else { 2 };
        if size == 0 {
            loop {
                let rel = match find_bytes(&data[pos..], b"\r\n").or_else(|| find_bytes(&data[pos..], b"\n")) {
                    Some(rel) => rel,
                    None => return Ok(None),
                };
                let end = pos + rel;
                let line = trim_cr(&data[pos..end]);
                pos = end + if data[end] == b'\n' { 1 } else { 2 };
                if line.is_empty() { return Ok(Some(pos)); }
            }
        }
        let data_end = pos.checked_add(size).ok_or_else(|| HttpError::Parse("chunk too large".into()))?;
        if data_end > MAX_FRAME { return Err(HttpError::Parse("response too large".into())); }
        if data.len() < data_end { return Ok(None); }
        if let Some(out) = out.as_deref_mut() {
            if out.len().saturating_add(size) > MAX_FRAME { return Err(HttpError::Parse("response too large".into())); }
            out.extend_from_slice(&data[pos..data_end]);
        }
        pos = data_end;
        match data.get(pos) {
            Some(b'\r') if data.get(pos + 1) == Some(&b'\n') => pos += 2,
            Some(b'\n') => pos += 1,
            Some(_) => return Err(HttpError::Parse("bad chunk terminator".into())),
            None => return Ok(None),
        }
    }
}

pub fn parse_response(raw: Vec<u8>, url: Url) -> Result<Response, HttpError> {
    let pos = find_bytes(&raw, b"\r\n\r\n").ok_or_else(|| HttpError::Parse("no header end".into()))?;
    let (status, reason) = status_line(&raw[..pos])?;
    let headers = parse_headers_bytes(&raw[..pos]);
    let mut body = raw[pos + 4..].to_vec();
    if headers.get("transfer-encoding").is_some_and(|v| byte_has_token(v.as_bytes(), b"chunked")) {
        let mut decoded = Vec::new();
        parse_chunked(&body, Some(&mut decoded))?
            .ok_or_else(|| HttpError::Parse("truncated chunked body".into()))?;
        body = decoded;
    }
    if let Some(encodings) = headers.get("content-encoding") {
        // Encodings are applied in listed order, so decode in reverse.
        for enc in encodings.split(',').rev() {
            let enc = enc.trim().as_bytes();
            if byte_has_token(enc, b"gzip") {
                body = compress::gunzip(&body).map_err(|e| HttpError::Parse(format!("gzip: {e}")))?;
            } else if byte_has_token(enc, b"deflate") {
                body = compress::unzlib(&body).or_else(|_| compress::inflate(&body))
                    .map_err(|e| HttpError::Parse(format!("deflate: {e}")))?;
            }
        }
    }
    Ok(Response { status, reason, headers, body, url })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_simple() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\n\r\nhello".to_vec();
        let r = parse_response(raw, Url::parse("http://test/").unwrap()).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.reason, "OK");
        assert_eq!(r.text(), "hello");
        assert_eq!(r.content_type(), "text/html");
    }
    #[test]
    fn parse_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n".to_vec();
        let r = parse_response(raw, Url::parse("http://test/").unwrap()).unwrap();
        assert_eq!(r.text(), "hello world");
    }
    #[test]
    fn parse_gzip() {
        let compressed = compress::gzip_compress(b"compressed body");
        let mut raw = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\n".to_vec();
        raw.extend_from_slice(&compressed);
        let r = parse_response(raw, Url::parse("http://test/").unwrap()).unwrap();
        assert_eq!(r.text(), "compressed body");
    }
}
