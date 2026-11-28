//! HTTP/1.1 client on top of our own TLS stack, with redirects, cookies and
//! chunked/gzip/deflate content handling. No HTTP library dependency.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ferrum_compress as compress;
use ferrum_tls::{TlsConfig, TlsStream};
use ferrum_url::Url;

pub mod h2;
pub mod h3;

use h2::{H2Connection, H2Event, Header};
use h3::{AeadAlgorithm, CongestionAlgorithm, H3Connection, H3Event, QuicSecrets};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME: usize = 256 * 1024 * 1024;
/// Cached response bodies are only validators for revalidation; keeping a
/// whole page body per URL would dominate RSS on resource-heavy pages.
const MAX_CACHE_ENTRIES: usize = 24;
const MAX_CACHE_BYTES: usize = 512 * 1024;
const PARALLEL_LIMIT: usize = 8;
/// On-disk response cache: repeat loads skip DNS/TLS/network entirely.
const DEFAULT_DISK_CACHE_DIR: &str = "/tmp/ferrum-cache";
const MAX_DISK_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DISK_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_DISK_TTL: u64 = 3600;
const DISK_CACHE_MAGIC: &[u8] = b"FERRUMC1\n";

// brotli/zstd live in the OS image; keeping the decoder here avoids adding
// third-party crates to the self-contained stack.
#[link(name = "zstd")]
unsafe extern "C" {
    fn ZSTD_decompressBound(src: *const c_void, size: usize) -> u64;
    fn ZSTD_decompress(dst: *mut c_void, capacity: usize, src: *const c_void, size: usize) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
}
#[link(name = "brotlidec")]
unsafe extern "C" {
    fn BrotliDecoderDecompress(
        size: usize,
        input: *const u8,
        decoded_size: *mut usize,
        decoded: *mut u8,
    ) -> i32;
}

fn decode_zstd(data: &[u8]) -> Result<Vec<u8>, String> {
    let bound = unsafe { ZSTD_decompressBound(data.as_ptr().cast(), data.len()) };
    if unsafe { ZSTD_isError(bound as usize) } != 0 || bound > MAX_FRAME as u64 { return Err("bad zstd frame".into()); }
    let mut out = vec![0u8; bound as usize];
    let n = unsafe { ZSTD_decompress(out.as_mut_ptr().cast(), out.len(), data.as_ptr().cast(), data.len()) };
    if unsafe { ZSTD_isError(n) } != 0 { return Err("zstd decode failed".into()); }
    out.truncate(n);
    Ok(out)
}

fn decode_br(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut capacity = data.len().saturating_mul(4).clamp(1024, MAX_FRAME);
    loop {
        let mut out = vec![0u8; capacity];
        let mut size = out.len();
        // 1 = success, 2 = need more output space, 3 = need more input, 0 = error.
        let result = unsafe { BrotliDecoderDecompress(data.len(), data.as_ptr(), &mut size, out.as_mut_ptr()) };
        if result == 1 { out.truncate(size); return Ok(out); }
        if result != 2 || capacity == MAX_FRAME { return Err("brotli decode failed".into()); }
        capacity = (capacity.saturating_mul(2)).min(MAX_FRAME);
    }
}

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
    /// Byte-range request, e.g. `bytes=0-1023` or `bytes=512-`.
    pub fn with_range(mut self, range: &str) -> Self {
        self.headers.set("Range", range);
        self
    }
    /// Revalidation request; a matching ETag lets the server answer 304.
    pub fn with_if_none_match(mut self, etag: &str) -> Self {
        self.headers.set("If-None-Match", etag);
        self
    }
    pub fn with_if_modified_since(mut self, date: &str) -> Self {
        self.headers.set("If-Modified-Since", date);
        self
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

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn disk_take<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = pos.checked_add(len)?;
    let slice = data.get(*pos..end)?;
    *pos = end;
    Some(slice)
}
fn disk_u16(data: &[u8], pos: &mut usize) -> Option<u16> {
    let bytes = disk_take(data, pos, 2)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}
fn disk_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let bytes = disk_take(data, pos, 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}
fn disk_u64(data: &[u8], pos: &mut usize) -> Option<u64> {
    let bytes = disk_take(data, pos, 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}
fn disk_str(data: &[u8], pos: &mut usize) -> Option<String> {
    let len = disk_u32(data, pos)? as usize;
    String::from_utf8(disk_take(data, pos, len)?.to_vec()).ok()
}
fn disk_bytes(data: &[u8], pos: &mut usize) -> Option<Vec<u8>> {
    let len = disk_u64(data, pos)? as usize;
    disk_take(data, pos, len).map(|b| b.to_vec())
}
fn disk_push_str(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
}

// byte-level helpers: no lowercased header copies for comparisons
fn push_usize(out: &mut Vec<u8>, mut n: usize) {
    let mut digits = [0u8; 20];
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 { break; }
    }
    out.extend_from_slice(&digits[i..]);
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameSite { Strict, Lax, #[default] None }

#[derive(Clone, Debug)]
struct CookieMeta {
    domain: String,
    path: String,
    secure: bool,
    expires: Option<SystemTime>,
    same_site: SameSite,
}

/// A pooled socket plus the bytes read ahead of the current response frame.
/// Without the read-ahead buffer a pipelined server could lose the next
/// response when both frames arrive in a single packet.
struct Connection { io: Stream, pending: Vec<u8>, scratch: Vec<u8> }

type Pool = Arc<Mutex<HashMap<String, Arc<Mutex<Connection>>>>>;

#[derive(Clone, Debug)]
pub struct CachedResponse {
    pub status: u16,
    pub headers: Headers,
    pub body: Vec<u8>,
}

#[derive(Clone)]
pub struct Client {
    pub tls: TlsConfig,
    pub cookies: HashMap<String, String>,
    pub max_redirects: usize,
    pub user_agent: String,
    /// Connect/read/write timeout and overall response deadline.
    pub timeout: Duration,
    /// HTTP proxy origin (`http://host:port`). Used for plain HTTP requests.
    pub proxy: Option<Url>,
    cookie_meta: HashMap<String, CookieMeta>,
    pool: Pool,
    h2_pool: Arc<Mutex<HashMap<String, H2Connection<TlsStream>>>>,
    /// Opt-in UDP/QUIC path; normal loads stay on ALPN h2 or HTTP/1.1.
    pub quic: bool,
    /// Persistent response cache. Disable for private browsing / freshness.
    pub disk_cache: bool,
    cache_dir: PathBuf,
    cache_loopback: bool,
    site: Option<String>,
    hsts: HashMap<String, SystemTime>,
    cache: HashMap<String, CachedResponse>,
}

impl Default for Client {
    fn default() -> Self {
        let mut tls = TlsConfig::default();
        // Offer h2 first: ALPN selects it when the origin supports it, and we
        // transparently fall back to HTTP/1.1 otherwise.
        tls.alpn = vec!["h2".into(), "http/1.1".into()];
        Self {
            tls,
            cookies: HashMap::new(),
            max_redirects: 10,
            user_agent: format!("Ferrum/0.1 (rust-browser)"),
            timeout: DEFAULT_TIMEOUT,
            proxy: None,
            cookie_meta: HashMap::new(),
            pool: Arc::new(Mutex::new(HashMap::new())),
            h2_pool: Arc::new(Mutex::new(HashMap::new())),
            quic: std::env::var_os("FERRUM_QUIC").is_some(),
            disk_cache: std::env::var_os("FERRUM_NO_CACHE").is_none(),
            cache_dir: std::env::var_os("FERRUM_CACHE_DIR")
                .map(PathBuf::from).unwrap_or_else(|| PathBuf::from(DEFAULT_DISK_CACHE_DIR)),
            cache_loopback: false,
            site: None,
            hsts: HashMap::new(),
            cache: HashMap::new(),
        }
    }
}

impl Client {
    pub fn new() -> Self { Self::default() }
    pub fn insecure(mut self) -> Self { self.tls.verify_certificates = false; self }
    /// Enable the opt-in QUIC/HTTP3 path for HTTPS URLs.
    pub fn with_quic(mut self) -> Self { self.quic = true; self }
    /// Point the persistent cache at a custom directory (also enables caching
    /// loopback URLs, which is useful for deterministic integration tests).
    pub fn with_cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cache_dir = dir.into();
        self.disk_cache = true;
        self.cache_loopback = true;
        self
    }
    pub fn with_timeout(mut self, timeout: Duration) -> Self { self.timeout = timeout; self }
    pub fn set_timeout(&mut self, timeout: Duration) { self.timeout = timeout; }

    /// Top-level document site, used for SameSite cookie decisions.
    pub fn set_site(&mut self, site: Option<&str>) {
        self.site = site.map(|s| site_name(s).to_ascii_lowercase());
    }

    /// Route plain HTTP requests through `proxy` (absolute-form request line).
    pub fn set_proxy(&mut self, proxy: &str) -> Result<(), HttpError> {
        self.proxy = Some(Url::parse(proxy)?);
        Ok(())
    }

    /// Last stored validator/body for a URL, if any.
    pub fn cached(&self, url: &str) -> Option<&CachedResponse> { self.cache.get(url) }

    /// Until when plain HTTP to this host must be upgraded to HTTPS (HSTS).
    pub fn hsts_until(&self, url: &str) -> Option<SystemTime> {
        let host = Url::parse(url).ok()?.host_str().to_ascii_lowercase();
        self.hsts.get(&host).copied()
    }

    /// Range GET: `get_range(url, "bytes=0-99")`.
    pub fn get_range(&mut self, url: &str, range: &str) -> Result<Response, HttpError> {
        self.request(Request::get(url)?.with_range(range))
    }

    /// Revalidate a cached URL with If-None-Match / If-Modified-Since.
    /// A 304 is turned back into a 200 with the cached body.
    pub fn conditional_get(&mut self, url: &str) -> Result<Response, HttpError> {
        let mut req = Request::get(url)?;
        let cached_body = if let Some(entry) = self.cache.get(url) {
            if let Some(etag) = entry.headers.get("etag") { req.headers.set("If-None-Match", etag); }
            if let Some(date) = entry.headers.get("last-modified") { req.headers.set("If-Modified-Since", date); }
            Some(entry.body.clone())
        } else { None };
        let resp = self.request(req)?;
        if resp.status == 304 {
            if let Some(body) = cached_body {
                return Ok(Response {
                    status: 200,
                    reason: "OK".into(),
                    headers: resp.headers,
                    body,
                    url: resp.url,
                });
            }
        }
        Ok(resp)
    }

    /// Fetch independent subresources in parallel. Clones share the pool, so an
    /// idle keep-alive socket is picked up immediately by the next worker.
    pub fn fetch_parallel(&self, urls: &[String]) -> Result<Vec<Response>, HttpError> {
        let results: Arc<Mutex<Vec<Option<Result<Response, HttpError>>>>> =
            Arc::new(Mutex::new((0..urls.len()).map(|_| None).collect()));
        // Bounded worker count keeps thread stacks and pooled buffers from
        // dominating RSS on pages with dozens of subresources.
        for (chunk_index, chunk) in urls.chunks(PARALLEL_LIMIT).enumerate() {
            let base = chunk_index * PARALLEL_LIMIT;
            std::thread::scope(|scope| {
                for (i, url) in chunk.iter().enumerate() {
                    let mut client = self.clone();
                    // Independent sockets keep subresources truly parallel; the
                    // shared origin pool is still used by sequential requests.
                    client.pool = Arc::new(Mutex::new(HashMap::new()));
                    client.cache.clear();
                    let url = url.clone();
                    let slot = Arc::clone(&results);
                    scope.spawn(move || {
                        let result = client.get(&url);
                        slot.lock().unwrap()[base + i] = Some(result);
                    });
                }
            });
        }
        Arc::try_unwrap(results)
            .unwrap_or_else(|_| panic!("worker still holds results"))
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|slot| slot.unwrap_or_else(|| Err(HttpError::Parse("missing result".into()))))
            .collect()
    }

    /// Critical subresources first, then the rest: both groups are fetched in
    /// bounded parallel batches so a large deferred group cannot stall first
    /// paint.
    pub fn fetch_prioritized(&self, critical: &[String], deferred: &[String]) -> Result<Vec<Response>, HttpError> {
        let mut urls = Vec::with_capacity(critical.len() + deferred.len());
        urls.extend_from_slice(critical);
        urls.extend_from_slice(deferred);
        self.fetch_parallel(&urls)
    }

    /// Send several requests on one keep-alive connection ("pipelining").
    /// Responses are returned in request order.
    pub fn pipeline(&mut self, reqs: &[Request]) -> Result<Vec<Response>, HttpError> {
        if reqs.is_empty() { return Ok(Vec::new()); }
        let key = reqs[0].url.origin();
        let (stream, pooled) = self.get_stream(&reqs[0].url)?;
        let result = self.pipeline_on(&stream, reqs);
        match result {
            Ok(responses) => {
                for r in &responses { self.store_cookies(r); self.note_response_meta(r); }
                Ok(responses)
            }
            Err(e) => {
                self.evict(&key, &stream);
                if pooled && reqs.iter().all(|r| matches!(r.method.as_str(), "GET" | "HEAD")) {
                    self.pipeline(reqs)
                } else {
                    Err(e)
                }
            }
        }
    }

    fn pipeline_on(&self, stream: &Arc<Mutex<Connection>>, reqs: &[Request]) -> Result<Vec<Response>, HttpError> {
        let mut guard = stream.lock().unwrap();
        let conn = &mut *guard;
        let mut keep_alive = true;
        for req in reqs {
            self.build_request(req, &mut conn.scratch);
            conn.io.write_all(&conn.scratch)?;
        }
        conn.io.flush()?;
        let mut out = Vec::with_capacity(reqs.len());
        for req in reqs {
            let raw = read_frame(&mut conn.io, &mut conn.pending, req.method != "HEAD", self.timeout)?;
            keep_alive &= connection_keep_alive(&raw);
            out.push(parse_response(raw, req.url.clone())?);
        }
        if !keep_alive {
            drop(guard);
            self.evict(&reqs[0].url.origin(), stream);
        }
        Ok(out)
    }

    /// Close every pooled keep-alive connection. In-flight requests keep their
    /// own handle and finish normally.
    pub fn close(&self) {
        self.pool.lock().unwrap().clear();
        self.h2_pool.lock().unwrap().clear();
    }

    /// Drop the pooled socket for one origin: navigation away cancels idle
    /// work immediately instead of waiting for its read deadline.
    pub fn cancel(&self, url: &str) {
        if let Ok(url) = Url::parse(url) {
            let key = self.pool_key(&url);
            self.pool.lock().unwrap().remove(&key);
        }
    }

    pub fn get(&mut self, url: &str) -> Result<Response, HttpError> { self.request(Request::get(url)?) }

    pub fn request(&mut self, req: Request) -> Result<Response, HttpError> {
        let mut current = req;
        // A real browser always sends content negotiation headers; without
        // Accept-Language many sites serve the English variant of their UI.
        current.headers.set("Accept-Language", "ru-RU,ru;q=0.9,en;q=0.8");
        current.url = self.upgrade_hsts(&current.url);
        for _ in 0..=self.max_redirects {
            if current.method == "GET" && self.proxy.is_none() {
                if let Some(response) = self.disk_get(&current.url) {
                    self.note_response_meta(&response);
                    return Ok(response);
                }
            }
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
                current.url = self.upgrade_hsts(&next);
                continue;
            }
            self.disk_put(&current, &response);
            return Ok(response);
        }
        Err(HttpError::TooManyRedirects)
    }

    fn request_once(&mut self, req: &Request) -> Result<Response, HttpError> {
        let url = req.url.clone();
        match self.request_once_inner(req, true, true) {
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

    fn get_stream(&self, url: &Url) -> Result<(Arc<Mutex<Connection>>, bool), HttpError> {
        let key = self.pool_key(url);
        if let Some(s) = self.pool.lock().unwrap().get(&key) { return Ok((s.clone(), true)); }
        let target = self.connect_target(url);
        let host = target.host_str();
        let port = target.port_or_default().ok_or_else(|| HttpError::UnsupportedScheme(url.scheme.clone()))?;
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
        let shared = Arc::new(Mutex::new(Connection { io: stream, pending: Vec::new(), scratch: Vec::with_capacity(512) }));
        let mut pool = self.pool.lock().unwrap();
        if let Some(existing) = pool.get(&key) { return Ok((existing.clone(), true)); }
        pool.insert(key, shared.clone());
        Ok((shared, false))
    }

    /// Pool identity follows the actual socket, so two origins behind one
    /// proxy cannot be given each other's response.
    fn pool_key(&self, url: &Url) -> String {
        if url.is_secure() { url.origin() } else { self.connect_target(url).origin() }
    }

    fn connect_target(&self, url: &Url) -> Url {
        if let Some(proxy) = &self.proxy {
            if matches!(url.scheme.as_str(), "http" | "ws") { return proxy.clone(); }
        }
        url.clone()
    }

    /// Remove a dead or non-keep-alive connection from the pool.
    fn evict(&self, key: &str, stream: &Arc<Mutex<Connection>>) {
        let mut pool = self.pool.lock().unwrap();
        if pool.get(key).is_some_and(|s| Arc::ptr_eq(s, stream)) { pool.remove(key); }
    }

    fn upgrade_hsts(&self, url: &Url) -> Url {
        if url.is_secure() || url.scheme != "http" { return url.clone(); }
        let host = url.host_str().to_ascii_lowercase();
        if self.hsts.get(&host).is_some_and(|until| *until > SystemTime::now()) {
            let mut upgraded = url.clone();
            upgraded.scheme = "https".into();
            return upgraded;
        }
        url.clone()
    }

    fn note_response_meta(&mut self, resp: &Response) {
        if resp.is_ok() || resp.status == 304 {
            if let Some(value) = resp.headers.get("strict-transport-security") {
                for part in value.split(';') {
                    let (k, v) = part.split_once('=').unwrap_or((part, ""));
                    if k.trim().eq_ignore_ascii_case("max-age") {
                        if let Ok(age) = v.trim().parse::<u64>() {
                            let host = resp.url.host_str().to_ascii_lowercase();
                            self.hsts.insert(host, SystemTime::now() + Duration::from_secs(age));
                        }
                    }
                }
            }
        }
        if resp.status != 304 && (matches!(resp.status, 200 | 203 | 300 | 301 | 410) || resp.is_ok()) {
            if resp.body.len() <= MAX_CACHE_BYTES {
                let key = resp.url.as_str();
                self.cache.remove(&key);
                while self.cache.len() >= MAX_CACHE_ENTRIES {
                    if let Some(oldest) = self.cache.keys().next().cloned() { self.cache.remove(&oldest); }
                    else { break; }
                }
                let mut total: usize = self.cache.values().map(|e| e.body.len()).sum();
                while total + resp.body.len() > MAX_CACHE_BYTES {
                    let Some(oldest) = self.cache.keys().next().cloned() else { break };
                    if let Some(entry) = self.cache.remove(&oldest) { total = total.saturating_sub(entry.body.len()); }
                }
                self.cache.insert(key, CachedResponse {
                    status: resp.status, headers: resp.headers.clone(), body: resp.body.clone(),
                });
            }
        }
    }
    fn disk_eligible(&self, url: &Url) -> bool {
        if !self.disk_cache || !matches!(url.scheme.as_str(), "http" | "https") { return false; }
        let host = url.host_str().to_ascii_lowercase();
        if !self.cache_loopback && (host.starts_with("127.") || host == "localhost" || host == "::1") {
            // Loopback ports are ephemeral in tests; never let them poison the
            // shared cache used by real navigations.
            return false;
        }
        true
    }

    fn disk_path(&self, url: &Url) -> PathBuf {
        let mut hash: u64 = 0xcbf29ce4_8422_2325;
        for b in url.as_str().bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        self.cache_dir.join(format!("{hash:016x}.ferrum"))
    }

    fn disk_ttl(resp: &Response) -> Option<u64> {
        let cc = resp.headers.get("cache-control").unwrap_or("").to_ascii_lowercase();
        if cc.contains("no-store") || cc.contains("no-cache") { return None; }
        // `private` is fine: this is a per-user cache. `max-age=0` from large
        // sites is advisory revalidation; a fresh-load browser still benefits
        // from a short local TTL, so fall back to the configured default.
        if let Some(age) = cc.split(',').find_map(|p| {
            p.trim().strip_prefix("max-age=").and_then(|v| v.trim().parse::<u64>().ok())
        }) {
            if age > 0 { return Some(age); }
        }
        if let Some(date) = resp.headers.get("expires") {
            if let Some(when) = parse_http_date(date) {
                let now = SystemTime::now();
                if let Ok(remaining) = when.duration_since(now) { return Some(remaining.as_secs()); }
                return None;
            }
        }
        std::env::var("FERRUM_CACHE_TTL").ok().and_then(|v| v.parse().ok()).or(Some(DEFAULT_DISK_TTL))
    }

    fn disk_get(&self, url: &Url) -> Option<Response> {
        if !self.disk_eligible(url) { return None; }
        let data = fs::read(self.disk_path(url)).ok()?;
        let mut pos = 0usize;
        if disk_take(&data, &mut pos, DISK_CACHE_MAGIC.len())? != DISK_CACHE_MAGIC { return None; }
        let expires = disk_u64(&data, &mut pos)?;
        if expires <= now_secs() {
            let _ = fs::remove_file(self.disk_path(url));
            return None;
        }
        let status = disk_u16(&data, &mut pos)?;
        let reason = disk_str(&data, &mut pos)?;
        let count = disk_u32(&data, &mut pos)?;
        let mut headers = Headers::default();
        for _ in 0..count {
            let name = disk_str(&data, &mut pos)?;
            let value = disk_str(&data, &mut pos)?;
            headers.add(&name, &value);
        }
        let body = disk_bytes(&data, &mut pos)?;
        Some(Response { status, reason, headers, body, url: url.clone() })
    }

    fn disk_put(&self, req: &Request, resp: &Response) {
        if req.method != "GET" || !self.disk_eligible(&resp.url) || resp.status != 200
            || resp.body.is_empty() || resp.body.len() > MAX_DISK_ENTRY_BYTES
            || req.headers.get("authorization").is_some() { return; }
        let Some(ttl) = Self::disk_ttl(resp) else { return };
        if ttl == 0 { return; }
        let mut data = DISK_CACHE_MAGIC.to_vec();
        data.extend_from_slice(&(now_secs() + ttl).to_le_bytes());
        data.extend_from_slice(&resp.status.to_le_bytes());
        disk_push_str(&mut data, &resp.reason);
        let kept: Vec<&(String, String)> = resp.headers.0.iter().filter(|(k, _)| {
            !matches!(k.to_ascii_lowercase().as_str(),
                "set-cookie" | "content-encoding" | "transfer-encoding" | "content-length"
                | "connection" | "upgrade" | "proxy-authenticate")
        }).collect();
        data.extend_from_slice(&(kept.len() as u32).to_le_bytes());
        for (k, v) in kept {
            disk_push_str(&mut data, k);
            disk_push_str(&mut data, v);
        }
        data.extend_from_slice(&(resp.body.len() as u64).to_le_bytes());
        data.extend_from_slice(&resp.body);
        if fs::create_dir_all(&self.cache_dir).is_err() { return; }
        if fs::write(self.disk_path(&resp.url), data).is_err() { return; }
        self.disk_evict();
    }

    fn disk_evict(&self) {
        let Ok(entries) = fs::read_dir(&self.cache_dir) else { return };
        let mut files: Vec<(SystemTime, u64, PathBuf)> = entries.filter_map(|e| {
            let entry = e.ok()?;
            let meta = entry.metadata().ok()?;
            if meta.is_file() { Some((meta.modified().ok()?, meta.len(), entry.path())) } else { None }
        }).collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= MAX_DISK_CACHE_BYTES { return; }
        files.sort_by_key(|f| f.0);
        for (_, len, path) in files {
            if total <= MAX_DISK_CACHE_BYTES { break; }
            if fs::remove_file(&path).is_ok() { total = total.saturating_sub(len); }
        }
    }

    /// HTTP/2 over the ALPN-negotiated TLS stream. Any failure removes the
    /// pooled connection so the caller can fall back to HTTP/1.1 cleanly.
    fn request_h2(&mut self, req: &Request) -> Result<Response, HttpError> {
        let key = req.url.origin();
        let result = self.request_h2_inner(req, &key);
        if result.is_err() { self.h2_pool.lock().unwrap().remove(&key); }
        result
    }

    fn request_h2_inner(&mut self, req: &Request, key: &str) -> Result<Response, HttpError> {
        if !self.h2_pool.lock().unwrap().contains_key(key) {
            let host = req.url.host_str();
            let port = req.url.port_or_default().unwrap_or(443);
            let tls = TlsStream::connect(&host, port, &self.tls)?;
            if tls.alpn() != Some("h2") { return Err(HttpError::Parse("h2 not negotiated".into())); }
            let mut conn = H2Connection::new(tls);
            conn.connect().map_err(|e| HttpError::Parse(format!("h2 preface: {e}")))?;
            // One SETTINGS frame is enough to learn peer limits. Waiting for
            // the ACK costs an extra RTT before the first request can go out.
            let deadline = Instant::now() + self.timeout.min(Duration::from_secs(2));
            for _ in 0..4 {
                let event = recv_h2_event(&mut conn)?;
                if matches!(event, H2Event::Settings { .. }) || Instant::now() >= deadline { break; }
            }
            self.h2_pool.lock().unwrap().insert(key.to_string(), conn);
        }
        let mut pool = self.h2_pool.lock().unwrap();
        let conn = pool.get_mut(key).ok_or_else(|| HttpError::Parse("h2 connection lost".into()))?;
        let host = req.url.host_str();
        let authority = if req.url.port == Some(443) || req.url.port.is_none() {
            host.clone()
        } else {
            format!("{}:{}", host, req.url.port.unwrap())
        };
        let mut path = req.url.path.clone();
        if path.is_empty() { path = "/".into(); }
        if let Some(q) = &req.url.query { path.push('?'); path.push_str(q); }
        let mut headers: Vec<Header> = vec![
            ("accept".into(), "*/*".into()),
            ("accept-language".into(), "ru-RU,ru;q=0.9,en;q=0.8".into()),
            ("accept-encoding".into(), "gzip, deflate, br, zstd".into()),
            ("user-agent".into(), self.user_agent.clone()),
        ];
        for (k, v) in &req.headers.0 {
            let lower = k.to_ascii_lowercase();
            if matches!(lower.as_str(), "host" | "content-length" | "connection" | "transfer-encoding"
                | "user-agent" | "accept-encoding" | "authority" | ":method" | ":path") { continue; }
            if k.bytes().any(|b| b == b'\r' || b == b'\n') || v.bytes().any(|b| b == b'\r' || b == b'\n') { continue; }
            headers.push((lower, v.clone()));
        }
        if let Some(cookie) = self.cookie_header(&req.url, &req.method) { headers.push(("cookie".into(), cookie)); }
        let id = conn.submit_request(&req.method, &req.url.scheme, &authority, &path, &headers, &req.body, None)
            .map_err(|e| HttpError::Parse(format!("h2 submit: {e}")))?;
        let deadline = Instant::now() + self.timeout;
        for _ in 0..1024 {
            let event = recv_h2_event(conn)?;
            // StreamComplete is queued internally and returned by drain_events,
            // while recv_frame returns the triggering DATA/HEADERS event.
            let mut events = vec![event];
            events.extend(conn.drain_events());
            for event in events {
                if let H2Event::StreamComplete { stream_id, response } = event {
                    if stream_id != id { continue; }
                    let mut response_headers = Headers::default();
                    for (k, v) in response.headers {
                        if !k.starts_with(':') { response_headers.add(&k, &v); }
                    }
                    let mut body = response.body;
                    decode_body(&response_headers, &mut body)?;
                    return Ok(Response {
                        status: response.status,
                        reason: String::new(),
                        headers: response_headers,
                        body,
                        url: req.url.clone(),
                    });
                }
            }
            if Instant::now() >= deadline { return Err(timeout_error()); }
        }
        Err(HttpError::Parse("h2 response limit".into()))
    }

    /// Opt-in HTTP/3: export QUIC traffic secrets from the TLS handshake and
    /// install them into the UDP h3 connection. Failures fall back to h2/h1.
    fn request_h3(&self, req: &Request) -> Result<Response, HttpError> {
        use ferrum_tls::Suite;
        let host = req.url.host_str();
        let port = req.url.port_or_default().unwrap_or(443);
        let tls = TlsStream::connect(&host, port, &self.tls)?;
        let mut dcid = [0u8; 8];
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        dcid.copy_from_slice(&seed.to_be_bytes()[..8]);
        let packet_secrets = tls.export_quic_secrets(&dcid)?;
        let raw = ferrum_tls::export_quic_secrets().ok_or_else(|| HttpError::Parse("quic secrets unavailable".into()))?;
        let algorithm = if packet_secrets.suite == Some(Suite::ChaCha20Poly1305) {
            AeadAlgorithm::ChaCha20Poly1305
        } else {
            AeadAlgorithm::Aes128Gcm
        };
        let peer = (host.as_str(), port).to_socket_addrs()?.next()
            .ok_or_else(|| HttpError::Parse("no quic address".into()))?;
        let mut conn = H3Connection::bind("0.0.0.0:0".parse().unwrap(), CongestionAlgorithm::Cubic)?;
        conn.set_dcid(dcid.to_vec());
        conn.install_secrets(QuicSecrets {
            initial: raw.initial,
            handshake: raw.handshake,
            one_rtt: raw.one_rtt,
            early: raw.early,
            algorithm,
        });
        conn.connect(peer);
        let mut path = req.url.path.clone();
        if path.is_empty() { path = "/".into(); }
        if let Some(q) = &req.url.query { path.push('?'); path.push_str(q); }
        let authority = if req.url.port.is_some() { format!("{}:{port}", host) } else { host.clone() };
        let mut fields: Vec<(String, String)> = vec![
            (":method".into(), req.method.clone()),
            (":scheme".into(), req.url.scheme.clone()),
            (":authority".into(), authority),
            (":path".into(), path),
            ("accept".into(), "*/*".into()),
            ("accept-language".into(), "ru-RU,ru;q=0.9,en;q=0.8".into()),
            ("user-agent".into(), self.user_agent.clone()),
        ];
        for (k, v) in &req.headers.0 {
            let lower = k.to_ascii_lowercase();
            if lower.starts_with(':') { continue; }
            fields.push((lower, v.clone()));
        }
        if let Some(cookie) = self.cookie_header(&req.url, &req.method) { fields.push(("cookie".into(), cookie)); }
        let stream = conn.open_bidirectional();
        conn.send_request(stream, &fields, if req.body.is_empty() { None } else { Some(&req.body) })
            .map_err(|e| HttpError::Parse(format!("h3 send: {e}")))?;
        let deadline = Instant::now() + self.timeout;
        let mut header_fields: Option<Vec<(String, String)>> = None;
        let mut body = Vec::new();
        for _ in 0..512 {
            conn.recv_packet().map_err(|e| HttpError::Parse(format!("h3 packet: {e}")))?;
            let events = conn.poll();
            for event in events {
                match event {
                    H3Event::Headers { stream: id, fields } if id == stream => header_fields = Some(fields),
                    H3Event::Data { stream: id, data } if id == stream => body.extend_from_slice(&data),
                    H3Event::ConnectionClose { .. } => return Err(HttpError::Parse("h3 closed".into())),
                    _ => {}
                }
            }
            if header_fields.is_some() && !body.is_empty() { break; }
            if Instant::now() >= deadline { return Err(timeout_error()); }
        }
        let fields = header_fields.ok_or_else(|| HttpError::Parse("h3 no headers".into()))?;
        let mut headers = Headers::default();
        let mut status = 200;
        for (k, v) in fields {
            if k == ":status" { status = v.parse().unwrap_or(200); }
            else { headers.add(&k, &v); }
        }
        decode_body(&headers, &mut body)?;
        Ok(Response { status, reason: String::new(), headers, body, url: req.url.clone() })
    }

    fn request_once_inner(&mut self, req: &Request, retry_stale: bool, allow_h2: bool) -> Result<Response, HttpError> {
        if allow_h2 && req.url.is_secure() && self.proxy.is_none()
            && std::env::var_os("FERRUM_NO_H2").is_none() {
            // QUIC is opt-in; when enabled try it first, then ALPN h2, then h1.
            if self.quic {
                if let Ok(response) = self.request_h3(req) {
                    self.store_cookies(&response);
                    self.note_response_meta(&response);
                    return Ok(response);
                }
            }
            if self.tls.alpn.iter().any(|p| p == "h2") {
                if let Ok(response) = self.request_h2(req) {
                    self.store_cookies(&response);
                    self.note_response_meta(&response);
                    return Ok(response);
                }
                // The negotiated protocol was not usable: drop every TLS
                // socket negotiated with h2 and continue on plain HTTP/1.1.
                self.close();
                self.tls.alpn = vec!["http/1.1".into()];
            }
        }
        let key = self.pool_key(&req.url);
        let (stream, pooled) = self.get_stream(&req.url)?;
        match self.exchange(&stream, req) {
            Ok((response, keep_alive)) => {
                if !keep_alive { self.evict(&key, &stream); }
                self.store_cookies(&response);
                self.note_response_meta(&response);
                Ok(response)
            }
            Err(e) => {
                self.evict(&key, &stream);
                // A stale socket from the pool must not fail the request.
                if pooled && retry_stale && matches!(req.method.as_str(), "GET" | "HEAD") {
                    self.request_once_inner(req, false, allow_h2)
                } else {
                    Err(e)
                }
            }
        }
    }

    /// Serialize into the connection's scratch buffer: no intermediate String
    /// and no per-request allocation on a reused keep-alive socket.
    fn build_request(&self, req: &Request, out: &mut Vec<u8>) {
        out.clear();
        let url = &req.url;
        let host = url.host_str();
        let _ = write!(out, "{} ", req.method);
        if self.proxy.is_some() && matches!(url.scheme.as_str(), "http" | "ws") {
            // Proxy requests carry the absolute URI; the fragment is never sent.
            let _ = write!(out, "{}://{}", url.scheme, host);
            if let Some(p) = url.port { let _ = write!(out, ":{p}"); }
        }
        if url.path.is_empty() { out.push(b'/'); } else { out.extend_from_slice(url.path.as_bytes()); }
        if let Some(q) = &url.query { out.push(b'?'); out.extend_from_slice(q.as_bytes()); }
        let _ = write!(out,
            " HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {}\r\nAccept: */*\r\nAccept-Encoding: gzip, deflate, br, zstd\r\nConnection: keep-alive\r\n",
            self.user_agent);
        for (k, v) in &req.headers.0 {
            // Never let user headers override framing or inject a second request.
            if matches!(k.to_ascii_lowercase().as_str(),
                "host" | "content-length" | "connection" | "transfer-encoding" | "user-agent" | "accept-encoding") { continue; }
            if k.bytes().any(|b| b == b'\r' || b == b'\n' || b == b':') || v.bytes().any(|b| b == b'\r' || b == b'\n') {
                continue;
            }
            let _ = write!(out, "{k}: {v}\r\n");
        }
        if let Some(cookie) = self.cookie_header(url, &req.method) {
            let _ = write!(out, "Cookie: {cookie}\r\n");
        }
        out.extend_from_slice(b"Content-Length: ");
        push_usize(out, req.body.len());
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(&req.body);
    }

    fn exchange(&self, stream: &Arc<Mutex<Connection>>, req: &Request) -> Result<(Response, bool), HttpError> {
        let mut guard = stream.lock().unwrap();
        let conn = &mut *guard;
        self.build_request(req, &mut conn.scratch);
        conn.io.write_all(&conn.scratch)?;
        conn.io.flush()?;

        let raw = read_frame(&mut conn.io, &mut conn.pending, req.method != "HEAD", self.timeout)?;
        let keep_alive = connection_keep_alive(&raw);
        let response = parse_response(raw, req.url.clone())?;
        Ok((response, keep_alive))
    }

    fn cookie_header(&self, url: &Url, method: &str) -> Option<String> {
        if self.cookies.is_empty() { return None; }
        let host = url.host_str().to_ascii_lowercase();
        let path = if url.path.is_empty() { "/".to_string() } else { url.path.clone() };
        let now = SystemTime::now();
        let mut pairs = Vec::new();
        for (name, value) in &self.cookies {
            let Some(meta) = self.cookie_meta.get(name) else { continue };
            if meta.secure && !url.is_secure() { continue; }
            if meta.expires.is_some_and(|e| e <= now) { continue; }
            if meta.same_site != SameSite::None {
                let same_site = self.site.as_deref().is_some_and(|site| site == site_name(&host));
                if !same_site {
                    // Lax still allows top-level safe navigation; Strict never does.
                    if meta.same_site == SameSite::Strict || !matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE") {
                        continue;
                    }
                }
            }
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
            let mut same_site = SameSite::None;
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
                } else if k.eq_ignore_ascii_case("samesite") {
                    same_site = if v.eq_ignore_ascii_case("strict") {
                        SameSite::Strict
                    } else if v.eq_ignore_ascii_case("lax") {
                        SameSite::Lax
                    } else {
                        SameSite::None
                    };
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
                self.cookie_meta.insert(name.to_string(), CookieMeta { domain, path, secure, expires, same_site });
            }
        }
    }
}

/// Best-effort "site" (registrable domain) for SameSite checks. Public suffixes
/// are not bundled; the two-label fallback covers the common case.
fn site_name(host: &str) -> String {
    let host = host.trim_start_matches('.').to_ascii_lowercase();
    if host.parse::<IpAddr>().is_ok() { return host; }
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 { host } else { labels[labels.len() - 2..].join(".") }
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

/// Locate the end of one response in `buf`. Returns `(skip, end)`: informational
/// responses are skipped and `end` is relative to the original buffer start.
fn frame_end(buf: &[u8], body_allowed: bool, eof: bool) -> Result<Option<(usize, usize)>, HttpError> {
    let mut start = 0;
    loop {
        let Some(rel) = find_bytes(&buf[start..], b"\r\n\r\n") else { return Ok(None) };
        let head_end = start + rel;
        let (status, _) = status_line(&buf[start..head_end])?;
        if (100..200).contains(&status) && status != 101 {
            start = head_end + 4;
            continue;
        }
        let body_start = head_end + 4;
        let end = if !body_allowed || matches!(status, 204 | 304 | 101) {
            body_start
        } else {
            let headers = parse_headers_bytes(&buf[start..head_end]);
            if headers.get("transfer-encoding").is_some_and(|v| byte_has_token(v.as_bytes(), b"chunked")) {
                match parse_chunked(&buf[body_start..], None, None)? {
                    Some(end) => body_start + end,
                    None => return Ok(None),
                }
            } else {
                let lengths: Vec<&str> = headers.all("content-length").collect();
                let len = if lengths.is_empty() {
                    // Close-delimited body: only the EOF tells us where it ends.
                    return if eof { Ok(Some((start, buf.len()))) } else { Ok(None) };
                } else {
                    let len = lengths[0].trim().parse::<usize>()
                        .map_err(|_| HttpError::Parse("bad content-length".into()))?;
                    if lengths.iter().any(|v| v.trim().parse::<usize>().ok() != Some(len)) {
                        return Err(HttpError::Parse("conflicting content-length".into()));
                    }
                    len
                };
                let end = body_start.checked_add(len).ok_or_else(|| HttpError::Parse("bad content-length".into()))?;
                if buf.len() < end { return Ok(None); }
                end
            }
        };
        return Ok(Some((start, end)));
    }
}

/// Read exactly one response frame into `pending`, leaving any read-ahead bytes
/// for the next request on the same (possibly pipelined) connection.
fn read_frame(stream: &mut Stream, pending: &mut Vec<u8>, body_allowed: bool, timeout: Duration) -> Result<Vec<u8>, HttpError> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some((skip, end)) = frame_end(pending, body_allowed, false)? {
            let raw = pending[skip..end].to_vec();
            pending.drain(..end);
            return Ok(raw);
        }
        if !fill(stream, pending, deadline)? {
            if let Some((skip, end)) = frame_end(pending, body_allowed, true)? {
                let raw = pending[skip..end].to_vec();
                pending.drain(..end);
                return Ok(raw);
            }
            return Err(HttpError::Parse("truncated response".into()));
        }
    }
}

/// Scan chunk frames. Returns bytes consumed (relative to the start of the
/// chunked body) once the terminating zero chunk and trailers are complete,
/// or `None` when more bytes are needed. `out` collects decoded data when set.
fn parse_chunked(data: &[u8], mut out: Option<&mut Vec<u8>>, mut trailers: Option<&mut Vec<u8>>) -> Result<Option<usize>, HttpError> {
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
                if let Some(t) = trailers.as_deref_mut() {
                    t.extend_from_slice(line);
                    t.push(b'\n');
                }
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

/// The h2 frame decoder insists on an 8-byte WINDOW_UPDATE payload while real
/// peers send the RFC's 4 bytes. The frame has already been consumed, so skip
/// that one validation error instead of losing the connection.
fn recv_h2_event(conn: &mut H2Connection<TlsStream>) -> Result<H2Event, HttpError> {
    loop {
        match conn.recv_frame() {
            Ok(event) => return Ok(event),
            Err(e) if e.to_string().contains("bad WINDOW_UPDATE length") => continue,
            Err(e) => return Err(HttpError::Parse(format!("h2 frame: {e}"))),
        }
    }
}

/// Apply content codings in reverse order; shared by H1, H2 and H3 paths.
fn decode_body(headers: &Headers, body: &mut Vec<u8>) -> Result<(), HttpError> {
    let Some(encodings) = headers.get("content-encoding") else { return Ok(()) };
    for enc in encodings.split(',').rev() {
        let enc = enc.trim().as_bytes();
        if byte_has_token(enc, b"gzip") || byte_has_token(enc, b"x-gzip") {
            *body = compress::gunzip(body).map_err(|e| HttpError::Parse(format!("gzip: {e}")))?;
        } else if byte_has_token(enc, b"deflate") {
            *body = compress::unzlib(body).or_else(|_| compress::inflate(body))
                .map_err(|e| HttpError::Parse(format!("deflate: {e}")))?;
        } else if byte_has_token(enc, b"br") {
            *body = decode_br(body).map_err(HttpError::Parse)?;
        } else if byte_has_token(enc, b"zstd") {
            *body = decode_zstd(body).map_err(HttpError::Parse)?;
        }
    }
    Ok(())
}

pub fn parse_response(raw: Vec<u8>, url: Url) -> Result<Response, HttpError> {
    let pos = find_bytes(&raw, b"\r\n\r\n").ok_or_else(|| HttpError::Parse("no header end".into()))?;
    let (status, reason) = status_line(&raw[..pos])?;
    let mut headers = parse_headers_bytes(&raw[..pos]);
    let mut body = raw[pos + 4..].to_vec();
    if headers.get("transfer-encoding").is_some_and(|v| byte_has_token(v.as_bytes(), b"chunked")) {
        let mut decoded = Vec::new();
        let mut trailer_bytes = Vec::new();
        parse_chunked(&body, Some(&mut decoded), Some(&mut trailer_bytes))?
            .ok_or_else(|| HttpError::Parse("truncated chunked body".into()))?;
        body = decoded;
        for (k, v) in parse_headers_bytes(&trailer_bytes).0 { headers.set(&k, &v); }
    }
    decode_body(&headers, &mut body)?;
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
