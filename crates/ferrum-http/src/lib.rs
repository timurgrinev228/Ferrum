//! HTTP/1.1 client on top of our own TLS stack, with redirects, cookies and
//! chunked/gzip/deflate content handling. No HTTP library dependency.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use ferrum_compress as compress;
use ferrum_tls::{TlsConfig, TlsStream};
use ferrum_url::Url;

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

#[derive(Clone)]
pub struct Client {
    pub tls: TlsConfig,
    pub cookies: HashMap<String, String>,
    pub max_redirects: usize,
    pub user_agent: String,
    pool: std::sync::Arc<std::sync::Mutex<HashMap<String, std::sync::Arc<std::sync::Mutex<Stream>>>>>,
}

impl Default for Client {
    fn default() -> Self {
        Self {
            tls: TlsConfig::default(),
            cookies: HashMap::new(),
            max_redirects: 10,
            user_agent: format!("Ferrum/0.1 (rust-browser)"),
            pool: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }
}

impl Client {
    pub fn new() -> Self { Self::default() }
    pub fn insecure(mut self) -> Self { self.tls.verify_certificates = false; self }

    pub fn get(&mut self, url: &str) -> Result<Response, HttpError> { self.request(Request::get(url)?) }

    pub fn request(&mut self, req: Request) -> Result<Response, HttpError> {
        let mut current = req;
        for _ in 0..=self.max_redirects {
            let response = self.request_once(&current)?;
            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = response.headers.get("location") {
                    let next = current.url.join(loc)?;
                    if current.method != "GET" && matches!(response.status, 301 | 302 | 303) {
                        current.method = "GET".into();
                        current.body.clear();
                    }
                    current.url = next;
                    continue;
                }
            }
            return Ok(response);
        }
        Err(HttpError::TooManyRedirects)
    }

    fn request_once(&mut self, req: &Request) -> Result<Response, HttpError> {
        let url = req.url.clone();
        match self.request_once_inner(req) {
            Ok(r) => Ok(r),
            Err(e) if url.is_secure() && std::env::var_os("FERRUM_NO_CURL").is_none() => self.curl_fallback(&url).ok_or(e),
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
        while let Some(rel) = data[pos..].windows(4).position(|w| w == b"\r\n\r\n") {
            last_head_end = Some(pos + rel + 4);
            pos = pos + rel + 4;
            if pos >= data.len() { break; }
            if !data[pos..].starts_with(b"HTTP/") { break; }
        }
        let split = last_head_end?;
        let head = String::from_utf8_lossy(&data[..split]);
        let status_line = head.rsplit("HTTP/").next()?;
        let status = status_line.split_whitespace().nth(1)?.parse().ok()?;
        let mut headers = Headers::default();
        for line in head.split("\r\n") {
            if let Some((k, v)) = line.split_once(':') { headers.add(k.trim(), v.trim()); }
        }
        let body = data[split..].to_vec();
        Some(Response { status, reason: String::new(), headers, body, url: url.clone() })
    }

    fn get_stream(&self, url: &Url) -> Result<std::sync::Arc<std::sync::Mutex<Stream>>, HttpError> {
        let key = url.origin();
        if let Some(s) = self.pool.lock().unwrap().get(&key) { return Ok(s.clone()); }
        let host = url.host_str();
        let port = url.port_or_default().ok_or_else(|| HttpError::UnsupportedScheme(url.scheme.clone()))?;
        let stream = if url.is_secure() {
            Stream::Tls(TlsStream::connect(&host, port, &self.tls)?)
        } else if url.scheme == "http" || url.scheme == "ws" {
            let addrs: Vec<SocketAddr> = (host.as_str(), port).to_socket_addrs()?.collect();
            let mut connected = None;
            let mut last_err = None;
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                    Ok(s) => { connected = Some(s); break; }
                    Err(e) => last_err = Some(e),
                }
            }
            let s = connected.ok_or_else(|| {
                last_err.map(HttpError::Io).unwrap_or_else(|| HttpError::Parse("no address".into()))
            })?;
            s.set_read_timeout(Some(Duration::from_secs(2)))?;
            s.set_write_timeout(Some(Duration::from_secs(2)))?;
            Stream::Plain(s)
        } else {
            return Err(HttpError::UnsupportedScheme(url.scheme.clone()));
        };
        let shared = std::sync::Arc::new(std::sync::Mutex::new(stream));
        self.pool.lock().unwrap().insert(key, shared.clone());
        Ok(shared)
    }

    fn request_once_inner(&mut self, req: &Request) -> Result<Response, HttpError> {
        let url = &req.url;
        let host = url.host_str();
        let stream_arc = self.get_stream(url)?;
        let mut guard = stream_arc.lock().unwrap();
        let stream: &mut Stream = &mut guard;

        let mut path = url.path.clone();
        if path.is_empty() { path = "/".into(); }
        if let Some(q) = &url.query { path.push('?'); path.push_str(q); }
        let mut head = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: */*\r\nAccept-Encoding: gzip, deflate\r\nConnection: keep-alive\r\n",
            req.method, path, host, self.user_agent
        );
        for (k, v) in &req.headers.0 { head.push_str(&format!("{k}: {v}\r\n")); }
        if !self.cookies.is_empty() {
            let cookie = self.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
            head.push_str(&format!("Cookie: {cookie}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", req.body.len()));
        stream.write_all(head.as_bytes())?;
        stream.write_all(&req.body)?;

        let raw = read_response(stream)?;
        let response = parse_response(raw, url.clone())?;
        self.store_cookies(&response);
        Ok(response)
    }

    fn store_cookies(&mut self, resp: &Response) {
        for value in resp.headers.all("set-cookie") {
            if let Some(pair) = value.split(';').next() {
                if let Some((k, v)) = pair.split_once('=') {
                    self.cookies.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
    }
}

/// Read an HTTP response until Content-Length / chunked terminator (or EOF).
fn read_response(stream: &mut Stream) -> Result<Vec<u8>, HttpError> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = stream.read(&mut tmp)?;
        if n == 0 { break; }
        buf.extend_from_slice(&tmp[..n]);
        let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
        let head = String::from_utf8_lossy(&buf[..pos]);
        let content_len = head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") { v.trim().parse::<usize>().ok() } else { None }
        });
        if let Some(len) = content_len {
            if buf.len() >= pos + 4 + len { break; }
        } else if head.lines().any(|line| {
            line.split_once(':').map(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")).unwrap_or(false)
        }) {
            if buf[pos + 4..].windows(5).any(|w| w == b"0\r\n\r\n") { break; }
        }
    }
    Ok(buf)
}

pub fn parse_response(raw: Vec<u8>, url: Url) -> Result<Response, HttpError> {
    let pos = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| HttpError::Parse("no header end".into()))?;
    let head = String::from_utf8_lossy(&raw[..pos]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or_else(|| HttpError::Parse("no status line".into()))?;
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts.next().unwrap_or("");
    let status: u16 = parts.next().unwrap_or("0").parse().map_err(|_| HttpError::Parse("bad status".into()))?;
    let reason = parts.next().unwrap_or("").to_string();
    let mut headers = Headers::default();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') { headers.add(k.trim(), v.trim()); }
    }
    let mut body = raw[pos + 4..].to_vec();
    if headers.get("transfer-encoding").map(|v| v.to_ascii_lowercase().contains("chunked")).unwrap_or(false) {
        body = decode_chunked(&body)?;
    }
    match headers.get("content-encoding").map(|v| v.to_ascii_lowercase()) {
        Some(e) if e.contains("gzip") => body = compress::gunzip(&body).map_err(|e| HttpError::Parse(format!("gzip: {e}")))?,
        Some(e) if e.contains("deflate") => {
            body = compress::unzlib(&body).or_else(|_| compress::inflate(&body))
                .map_err(|e| HttpError::Parse(format!("deflate: {e}")))?;
        }
        _ => {}
    }
    Ok(Response { status, reason, headers, body, url })
}

fn decode_chunked(data: &[u8]) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut pos = 0;
    loop {
        let line_end = data[pos..].windows(2).position(|w| w == b"\r\n")
            .ok_or_else(|| HttpError::Parse("bad chunk header".into()))? + pos;
        let size_text = String::from_utf8_lossy(&data[pos..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| HttpError::Parse("bad chunk size".into()))?;
        pos = line_end + 2;
        if size == 0 { break; }
        if pos + size > data.len() { return Err(HttpError::Parse("truncated chunk".into())); }
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size + 2;
    }
    Ok(out)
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
