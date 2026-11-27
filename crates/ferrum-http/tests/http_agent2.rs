//! Integration tests for the HTTP/1.1 agent against a local TCP server.
//! Covers redirects, cookies, chunked transfer, gzip/deflate, timeouts and
//! keep-alive connection reuse. No external network or HTTP library.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ferrum_compress::{gzip_compress, zlib_compress};
use ferrum_http::{Client, HttpError, Request};

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

type Handler = Arc<dyn Fn(&Recorded, usize) -> Option<Vec<u8>> + Send + Sync>;

struct TestServer {
    base: String,
    hits: Arc<AtomicUsize>,
    conns: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl TestServer {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn conns(&self) -> usize {
        self.conns.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Recorded> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn spawn_server(handler: Handler) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let hits = Arc::new(AtomicUsize::new(0));
    let conns = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));

    let s_stop = stop.clone();
    let s_hits = hits.clone();
    let s_conns = conns.clone();
    let s_seen = seen.clone();
    let worker = thread::spawn(move || {
        while !s_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    s_conns.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut pending: Vec<u8> = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        if s_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => pending.extend_from_slice(&tmp[..n]),
                            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => continue,
                            Err(_) => break,
                        }
                        while let Some(req) = take_request(&mut pending).unwrap() {
                            let n = s_hits.fetch_add(1, Ordering::SeqCst) + 1;
                            s_seen.lock().unwrap().push(req.clone());
                            match handler(&req, n) {
                                Some(bytes) => {
                                    if stream.write_all(&bytes).is_err() || stream.flush().is_err() {
                                        break;
                                    }
                                }
                                // Simulate a server that accepts the request but stalls.
                                None => thread::sleep(Duration::from_millis(1200)),
                            }
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    });

    TestServer {
        base: format!("http://{addr}"),
        hits,
        conns,
        seen,
        stop,
        worker: Some(worker),
    }
}

fn take_request(buf: &mut Vec<u8>) -> std::io::Result<Option<Recorded>> {
    let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let head_end = pos + 4;
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let content_len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let end = head_end + content_len;
    if buf.len() < end {
        return Ok(None);
    }
    let body = buf[head_end..end].to_vec();
    buf.drain(..end);
    Ok(Some(Recorded { method, path, headers, body }))
}

fn reply(status: u16, reason: &str, extra: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n", body.len()).into_bytes();
    for (k, v) in extra {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"Connection: keep-alive\r\n\r\n");
    out.extend_from_slice(body);
    out
}

fn chunked_reply(chunks: &[&[u8]]) -> Vec<u8> {
    let mut out = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for chunk in chunks {
        out.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

#[test]
fn redirects_follow_location_and_rewrite_post_to_get() {
    let server = spawn_server(Arc::new(|req, _| match req.path.as_str() {
        "/start" => Some(reply(302, "Found", &[("Location", "/final")], b"moved")),
        "/post" => Some(reply(303, "See Other", &[("Location", "/after")], b"")),
        "/final" => Some(reply(200, "OK", &[("Content-Type", "text/plain")], b"done")),
        "/after" => Some(reply(200, "OK", &[], b"after")),
        _ => Some(reply(404, "Not Found", &[], b"")),
    }));

    let mut client = Client::new();
    let response = client.get(&server.url("/start")).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "done");
    assert_eq!(response.url.path, "/final");
    assert_eq!(response.content_type(), "text/plain");
    assert_eq!(server.hits(), 2);

    let mut request = Request::get(&server.url("/post")).unwrap();
    request.method = "POST".into();
    request.body = b"x=1".to_vec();
    let response = client.request(request).unwrap();
    assert_eq!(response.text(), "after");
    assert_eq!(server.hits(), 4);

    let seen = server.requests();
    let after = seen.iter().find(|r| r.path == "/after").unwrap();
    assert_eq!(after.method, "GET");
    assert!(after.body.is_empty());
    let post = seen.iter().find(|r| r.path == "/post").unwrap();
    assert_eq!(post.method, "POST");
    assert_eq!(post.body, b"x=1");
}

#[test]
fn redirect_loop_respects_max_redirects() {
    let server = spawn_server(Arc::new(|_, _| {
        Some(reply(302, "Found", &[("Location", "/loop")], b"again"))
    }));
    let mut client = Client::new();
    client.max_redirects = 2;

    let error = client.get(&server.url("/loop")).unwrap_err();
    assert!(matches!(error, HttpError::TooManyRedirects));
    assert_eq!(server.hits(), 3);
}

#[test]
fn cookies_are_stored_and_sent_on_next_request() {
    let server = spawn_server(Arc::new(|req, _| match req.path.as_str() {
        "/set" => Some(reply(
            200,
            "OK",
            &[("Set-Cookie", "sid=abc123; Path=/; HttpOnly")],
            b"set",
        )),
        "/check" => Some(reply(200, "OK", &[], b"checked")),
        _ => Some(reply(404, "Not Found", &[], b"")),
    }));

    let mut client = Client::new();
    assert_eq!(client.get(&server.url("/set")).unwrap().text(), "set");
    assert_eq!(client.cookies.get("sid").map(String::as_str), Some("abc123"));

    assert_eq!(client.get(&server.url("/check")).unwrap().text(), "checked");
    let seen = server.requests();
    assert_eq!(seen[0].header("cookie"), None);
    assert_eq!(seen[1].header("cookie"), Some("sid=abc123"));
}

#[test]
fn chunked_response_is_decoded() {
    let server = spawn_server(Arc::new(|req, _| match req.path.as_str() {
        "/chunked" => Some(chunked_reply(&[b"hello", b" world"])),
        _ => Some(reply(404, "Not Found", &[], b"")),
    }));

    let response = Client::new().get(&server.url("/chunked")).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.headers.get("transfer-encoding"), Some("chunked"));
    assert_eq!(response.text(), "hello world");
}

#[test]
fn gzip_and_deflate_responses_are_decoded() {
    let server = spawn_server(Arc::new(|req, _| match req.path.as_str() {
        "/gzip" => Some(reply(
            200,
            "OK",
            &[("Content-Encoding", "gzip")],
            &gzip_compress(b"gzip body"),
        )),
        "/deflate" => Some(reply(
            200,
            "OK",
            &[("Content-Encoding", "deflate")],
            &zlib_compress(b"deflate body"),
        )),
        _ => Some(reply(404, "Not Found", &[], b"")),
    }));

    let mut client = Client::new();
    assert_eq!(client.get(&server.url("/gzip")).unwrap().text(), "gzip body");
    assert_eq!(client.get(&server.url("/deflate")).unwrap().text(), "deflate body");
}

#[test]
fn stalled_server_triggers_read_timeout() {
    let server = spawn_server(Arc::new(|_, _| None));
    let mut client = Client::new().with_timeout(Duration::from_millis(400));
    let error = client.get(&server.url("/slow")).unwrap_err();
    assert!(matches!(error, HttpError::Io(_)));
    assert_eq!(server.hits(), 1);
}

#[test]
fn keep_alive_pool_reuses_one_connection() {
    let server = spawn_server(Arc::new(|req, _| match req.path.as_str() {
        "/one" => Some(reply(200, "OK", &[], b"one")),
        "/two" => Some(reply(200, "OK", &[], b"two")),
        _ => Some(reply(404, "Not Found", &[], b"")),
    }));

    let mut client = Client::new();
    assert_eq!(client.get(&server.url("/one")).unwrap().text(), "one");
    assert_eq!(client.get(&server.url("/two")).unwrap().text(), "two");
    assert_eq!(server.conns(), 1);
    assert_eq!(server.hits(), 2);
}
