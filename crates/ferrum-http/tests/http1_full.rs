//! Section F loopback matrix: framing, encodings, pipelining, revalidation,
//! cookies, redirects, HSTS/cache and proxy. std + OS codecs only.

use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ferrum_compress::{deflate_stored, gzip_compress};
use ferrum_http::{Client, Request};

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// One accepted connection. `pending` keeps bytes read ahead of the current
/// request, which is essential when the client pipelines several requests.
struct Peer { stream: std::net::TcpStream, pending: Vec<u8> }

impl Peer {
    fn request(&mut self) -> String {
        let mut tmp = [0u8; 4096];
        loop {
            if let Some(pos) = find(&self.pending, b"\r\n\r\n") {
                let head_end = pos + 4;
                let head = String::from_utf8_lossy(&self.pending[..head_end]).into_owned();
                let len = head.lines()
                    .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok()))
                    .unwrap_or(0);
                let need = head_end + len;
                if self.pending.len() >= need {
                    let text = String::from_utf8_lossy(&self.pending[..need]).into_owned();
                    self.pending.drain(..need);
                    return text;
                }
            }
            match self.stream.read(&mut tmp) {
                Ok(0) | Err(_) => return String::from_utf8_lossy(&self.pending).into_owned(),
                Ok(n) => self.pending.extend_from_slice(&tmp[..n]),
            }
        }
    }

    fn respond(&mut self, response: &[u8]) {
        let _ = self.stream.write_all(response);
        let _ = self.stream.flush();
    }
}

fn raw(status: u16, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

/// Loopback server with a request log; one handler invocation per connection.
fn serve<F>(mut handler: F) -> (String, Arc<Mutex<Vec<String>>>)
where F: FnMut(Peer, &Arc<Mutex<Vec<String>>>) + Send + 'static {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    let handler_log = Arc::clone(&log);
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    handler(Peer { stream, pending: Vec::new() }, &handler_log);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(2)),
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), seen)
}

fn url(base: &str, path: &str) -> String { format!("{base}{path}") }
fn logged(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> { log.lock().unwrap().clone() }
fn client() -> Client { Client::new().with_timeout(Duration::from_secs(2)) }

#[link(name = "zstd")]
unsafe extern "C" {
    fn ZSTD_compressBound(size: usize) -> usize;
    fn ZSTD_compress(dst: *mut c_void, cap: usize, src: *const c_void, size: usize, level: i32) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
}
#[link(name = "brotlienc")]
unsafe extern "C" {
    fn BrotliEncoderCompress(
        quality: i32, lgwin: i32, mode: i32, size: usize,
        input: *const u8, encoded_size: *mut usize, encoded: *mut u8,
    ) -> i32;
}

fn zstd_compress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; unsafe { ZSTD_compressBound(data.len()) }];
    let mut size = out.len();
    size = unsafe { ZSTD_compress(out.as_mut_ptr().cast(), size, data.as_ptr().cast(), data.len(), 3) };
    assert_eq!(unsafe { ZSTD_isError(size) }, 0);
    out.truncate(size);
    out
}

fn br_compress(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; data.len() + 512];
    let mut size = out.len();
    assert_eq!(unsafe { BrotliEncoderCompress(5, 22, 0, data.len(), data.as_ptr(), &mut size, out.as_mut_ptr()) }, 1);
    out.truncate(size);
    out
}

#[test]
fn content_encodings_gzip_deflate_br_zstd() {
    let gzip = gzip_compress(b"gzip body");
    let deflate = deflate_stored(b"deflate body");
    let br = br_compress(b"brotili body");
    let zstd = zstd_compress(b"zstd body");
    let (base, _) = serve(move |mut peer, _| {
        let request = peer.request();
        let (enc, data) = if request.contains("GET /gzip ") { ("gzip", gzip.clone()) }
            else if request.contains("GET /deflate ") { ("deflate", deflate.clone()) }
            else if request.contains("GET /br ") { ("br", br.clone()) }
            else { ("zstd", zstd.clone()) };
        let head = format!("HTTP/1.1 200 OK\r\nContent-Encoding: {enc}\r\nContent-Length: {}\r\n\r\n", data.len());
        let mut out = head.into_bytes();
        out.extend_from_slice(&data);
        peer.respond(&out);
    });
    let mut c = client();
    assert_eq!(c.get(&url(&base, "/gzip")).unwrap().text(), "gzip body");
    assert_eq!(c.get(&url(&base, "/deflate")).unwrap().text(), "deflate body");
    assert_eq!(c.get(&url(&base, "/br")).unwrap().text(), "brotili body");
    assert_eq!(c.get(&url(&base, "/zstd")).unwrap().text(), "zstd body");
}

#[test]
fn pipelining_uses_one_connection() {
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    let (base, log) = serve(move |mut peer, seen| {
        counter.fetch_add(1, Ordering::SeqCst);
        for i in 0..3 {
            let request = peer.request();
            assert!(request.contains(&format!("GET /p{i} HTTP/1.1")), "unexpected request: {request}");
            seen.lock().unwrap().push(request);
            peer.respond(&raw(200, "Content-Type: text/plain\r\n", format!("body{i}").as_bytes()));
        }
    });
    let reqs: Vec<Request> = (0..3)
        .map(|i| Request::get(&url(&base, &format!("/p{i}"))).unwrap())
        .collect();
    let responses = client().pipeline(&reqs).unwrap();
    assert_eq!(responses.iter().map(|r| r.text()).collect::<Vec<_>>(), vec!["body0", "body1", "body2"]);
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    assert_eq!(logged(&log).len(), 3);
}

#[test]
fn stale_pooled_connection_is_retried() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&attempts);
    let (base, log) = serve(move |mut peer, seen| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            let _ = peer.request();
            peer.respond(&raw(200, "", b"warm"));
            // Server drops the pooled socket after the second request without
            // answering it; the client must retry on a fresh connection.
            let _ = peer.request();
        } else {
            let request = peer.request();
            seen.lock().unwrap().push(request);
            peer.respond(&raw(200, "", b"retried"));
        }
    });
    let mut c = client();
    assert_eq!(c.get(&url(&base, "/warm")).unwrap().text(), "warm");
    assert_eq!(c.get(&url(&base, "/after")).unwrap().text(), "retried");
    assert!(logged(&log).iter().any(|r| r.contains("GET /after HTTP/1.1")));
}

#[test]
fn chunked_trailers_exposed() {
    let (base, _) = serve(|mut peer, _| {
        let _ = peer.request();
        peer.respond(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nbody\r\n0\r\nX-Checksum: 9f2c\r\nX-Done: yes\r\n\r\n");
    });
    let response = client().get(&url(&base, "/chunked")).unwrap();
    assert_eq!(response.text(), "body");
    assert_eq!(response.headers.get("x-checksum"), Some("9f2c"));
    assert_eq!(response.headers.get("x-done"), Some("yes"));
}

#[test]
fn range_and_conditional_revalidation() {
    let (base, log) = serve(move |mut peer, seen| {
        let request = peer.request();
        seen.lock().unwrap().push(request.clone());
        if request.contains("GET /range ") {
            assert!(request.contains("Range: bytes=3-6"));
            let body = b"defg";
            peer.respond(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-6/11\r\nContent-Length: 4\r\n\r\ndefg");
            let _ = body;
        } else if request.contains("If-None-Match: v1") {
            peer.respond(b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\n\r\n");
        } else {
            peer.respond(b"HTTP/1.1 200 OK\r\nETag: v1\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\nContent-Length: 6\r\n\r\ncached");
        }
    });
    let mut c = client();
    let range = c.get_range(&url(&base, "/range"), "bytes=3-6").unwrap();
    assert_eq!(range.status, 206);
    assert_eq!(range.headers.get("content-range"), Some("bytes 3-6/11"));
    assert_eq!(range.text(), "defg");

    let doc = url(&base, "/etag");
    assert_eq!(c.conditional_get(&doc).unwrap().text(), "cached");
    assert_eq!(c.cached(&doc).unwrap().headers.get("etag"), Some("v1"));
    let revalidated = c.conditional_get(&doc).unwrap();
    assert_eq!(revalidated.status, 200);
    assert_eq!(revalidated.text(), "cached");
    assert!(logged(&log).iter().any(|r| r.contains("If-None-Match: v1")));
    assert!(logged(&log).iter().any(|r| r.contains("If-Modified-Since: Wed, 21 Oct 2015")));
}

#[test]
fn cookie_jar_attributes() {
    let (base, log) = serve(move |mut peer, seen| {
        let request = peer.request();
        seen.lock().unwrap().push(request.clone());
        if request.contains("GET /set ") {
            peer.respond(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nSet-Cookie: sid=abc; Path=/app; SameSite=Strict; Max-Age=600\r\nSet-Cookie: exp=gone; Path=/app; Max-Age=0\r\nSet-Cookie: secure=1; Path=/app; Secure\r\n\r\n");
        } else {
            peer.respond(&raw(200, "", b"ok"));
        }
    });
    let mut c = client();
    c.set_site(Some("127.0.0.1"));
    c.get(&url(&base, "/set")).unwrap();
    c.get(&url(&base, "/app")).unwrap();
    c.get(&url(&base, "/other")).unwrap();
    let entries = logged(&log);
    let app = entries.iter().rev().find(|r| r.contains("GET /app ")).unwrap();
    assert!(app.contains("Cookie: sid=abc"));
    assert!(!app.contains("exp=gone"));
    assert!(!app.contains("secure=1"));
    let other = entries.iter().rev().find(|r| r.contains("GET /other ")).unwrap();
    assert!(!other.contains("Cookie:"));

    c.set_site(Some("example.com"));
    c.get(&url(&base, "/app")).unwrap();
    let cross = logged(&log);
    let cross_app = cross.iter().rev().find(|r| r.contains("GET /app ")).unwrap();
    assert!(!cross_app.contains("sid=abc"));

    c.set_site(Some("127.0.0.1"));
    c.get(&url(&base, "/app")).unwrap();
    assert!(logged(&log).iter().rev().find(|r| r.contains("GET /app ")).unwrap().contains("sid=abc"));
}

#[test]
fn redirects_and_hsts_cache() {
    let (target, target_log) = serve(move |mut peer, seen| {
        let request = peer.request();
        seen.lock().unwrap().push(request.clone());
        let extra = if request.contains("GET /final ") { "ETag: final\r\n" } else { "" };
        peer.respond(&raw(200, extra, b"landed"));
    });
    let target_addr = target.trim_start_matches("http://").to_string();
    let (origin, _) = serve(move |mut peer, _| {
        for _ in 0..2 {
            let request = peer.request();
            if request.contains("GET /start ") {
                peer.respond(&raw(302, &format!("Location: http://{target_addr}/final\r\n"), b""));
            } else if request.contains("POST /submit ") {
                peer.respond(&raw(303, &format!("Location: http://{target_addr}/final\r\n"), b""));
            } else {
                peer.respond(&raw(200, "", b"wrong"));
            }
        }
    });
    let final_url = url(&target, "/final");
    let mut req = Request::get(&url(&origin, "/start")).unwrap();
    req.headers.set("Authorization", "Bearer secret");
    let mut c = client();
    let response = c.request(req).unwrap();
    assert_eq!(response.text(), "landed");
    let final_requests = logged(&target_log);
    let final_request = final_requests.iter().find(|r| r.contains("GET /final ")).unwrap();
    assert!(!final_request.to_ascii_lowercase().contains("authorization"));
    assert_eq!(c.cached(&final_url).unwrap().headers.get("etag"), Some("final"));

    let mut post = Request::get(&url(&origin, "/submit")).unwrap();
    post.method = "POST".into();
    post.body = b"payload".to_vec();
    assert_eq!(c.request(post).unwrap().text(), "landed");
    assert!(logged(&target_log).iter().any(|r| r.contains("GET /final ")));
}

#[test]
fn hsts_max_age_is_recorded() {
    let (base, _) = serve(|mut peer, _| {
        let _ = peer.request();
        peer.respond(b"HTTP/1.1 200 OK\r\nStrict-Transport-Security: max-age=3600\r\nContent-Length: 2\r\n\r\nok");
    });
    let url = url(&base, "/secure");
    let mut c = client();
    assert_eq!(c.get(&url).unwrap().text(), "ok");
    assert!(c.hsts_until(&url).unwrap() > SystemTime::now());
}

#[test]
fn proxy_uses_absolute_form() {
    let (base, log) = serve(move |mut peer, seen| {
        let request = peer.request();
        seen.lock().unwrap().push(request);
        peer.respond(&raw(200, "", b"via proxy"));
    });
    let mut c = client();
    c.set_proxy(&base).unwrap();
    let response = c.get("http://example.invalid/p?q=1").unwrap();
    assert_eq!(response.text(), "via proxy");
    assert!(logged(&log).iter().any(|r| r.contains("GET http://example.invalid/p?q=1 HTTP/1.1")));
}

#[test]
fn disk_cache_avoids_second_network_request() {
    let dir = std::env::temp_dir().join(format!(
        "ferrum-disk-cache-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    let (base, log) = serve(move |mut peer, seen| {
        let request = peer.request();
        seen.lock().unwrap().push(request.clone());
        assert!(request.contains("GET /doc HTTP/1.1"), "{request}");
        peer.respond(&raw(200, "Cache-Control: max-age=3600\r\n", b"cached"));
    });
    let target = url(&base, "/doc");
    let mut first = Client::new().with_cache_dir(dir.clone());
    assert_eq!(first.get(&target).unwrap().text(), "cached");
    // A brand-new client has no in-memory state: the second load must come
    // from disk, with no DNS/TCP/TLS work at all.
    let mut second = Client::new().with_cache_dir(dir.clone());
    assert_eq!(second.get(&target).unwrap().text(), "cached");
    assert_eq!(logged(&log).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_budget_under_120ms() {
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    let (base, _) = serve(move |mut peer, _| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        let limit = if n == 0 { 49 } else { 1 };
        for _ in 0..limit {
            let request = peer.request();
            if request.is_empty() { break; }
            peer.respond(&raw(200, "Content-Type: text/plain\r\n", b"x"));
        }
    });
    let mut c = client();
    assert_eq!(c.get(&url(&base, "/warm")).unwrap().text(), "x");

    let started = Instant::now();
    for i in 0..48 {
        assert_eq!(c.get(&url(&base, &format!("/r{i}"))).unwrap().text(), "x");
    }
    let sequential = started.elapsed();
    eprintln!("HTTP budget: 48 keep-alive requests {sequential:?}");
    assert!(sequential < Duration::from_millis(120), "sequential keep-alive budget exceeded: {sequential:?}");
    assert_eq!(connections.load(Ordering::SeqCst), 1, "keep-alive must not reopen sockets");

    let subresources: Vec<String> = (0..8).map(|i| url(&base, &format!("/s{i}"))).collect();
    let started = Instant::now();
    let responses = c.fetch_parallel(&subresources).unwrap();
    let parallel = started.elapsed();
    eprintln!("HTTP budget: 8 parallel subresources {parallel:?}");
    assert!(parallel < Duration::from_millis(120), "parallel subresource budget exceeded: {parallel:?}");
    assert_eq!(responses.len(), 8);
    assert!(responses.iter().all(|r| r.text() == "x"));
    assert_eq!(c.fetch_prioritized(&subresources[..2], &subresources[2..]).unwrap().len(), 8);
    c.cancel(&subresources[0]);
}
