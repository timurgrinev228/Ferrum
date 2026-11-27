//! Integration coverage for the HTTP/1.1 agent: framing, keep-alive pool,
//! timeouts, redirects and cookies. Uses only std; no external test server.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ferrum_http::{Client, Request, parse_response};
use ferrum_url::Url;

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if find(&buf, b"\r\n\r\n").is_some() { break; }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn respond(stream: &mut TcpStream, response: &[u8]) {
    let _ = stream.write_all(response);
    let _ = stream.flush();
}

/// Spawn a loopback server. The handler runs once per accepted connection;
/// the returned counter lets tests assert keep-alive reuse vs reconnects.
fn spawn_server<F>(mut handler: F) -> (String, Arc<AtomicUsize>)
where
    F: FnMut(TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    handler(stream);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{addr}"), connections)
}

fn url(base: &str, path: &str) -> String { format!("{base}{path}") }

#[test]
fn parses_headers_without_lowercasing_or_whole_head_copy() {
    let raw = b"HTTP/1.1 200 OK\r\nCoNtEnT-TyPe: text/plain; charset=utf-8\r\nX-Dup: one\r\nx-dup: two\r\nX-Fold: first\r\n  second\r\nSet-Cookie: a=1; Path=/\r\nSet-Cookie: b=2\r\n\r\nbody".to_vec();
    let response = parse_response(raw, Url::parse("http://test/").unwrap()).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.reason, "OK");
    assert_eq!(response.content_type(), "text/plain");
    assert_eq!(response.headers.get("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(response.headers.get("x-fold"), Some("first second"));
    assert_eq!(response.headers.all("X-Dup").collect::<Vec<_>>(), vec!["one", "two"]);
    assert_eq!(response.headers.all("set-cookie").count(), 2);
    assert_eq!(response.text(), "body");
}

#[test]
fn skips_invalid_header_value_bytes_without_losing_response() {
    let mut raw = b"HTTP/1.1 200 OK\r\nX-Bad: \xff\xfe\r\nContent-Length: 2\r\n\r\nok".to_vec();
    let response = parse_response(raw.split_off(0), Url::parse("http://test/").unwrap()).unwrap();
    assert!(response.headers.get("x-bad").is_none());
    assert_eq!(response.text(), "ok");
}

#[test]
fn chunked_with_extensions_and_trailers() {
    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n5;name=value\r\nhello\r\n6\r\n world\r\n0\r\nX-Trailer: yes\r\n\r\n".to_vec();
    let response = parse_response(raw, Url::parse("http://test/").unwrap()).unwrap();
    assert_eq!(response.text(), "hello world");
}

#[test]
fn truncated_chunk_is_an_error() {
    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel".to_vec();
    assert!(parse_response(raw, Url::parse("http://test/").unwrap()).is_err());
}

#[test]
fn bad_chunk_terminator_is_an_error() {
    let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nxXX1\r\ny\r\n0\r\n\r\n".to_vec();
    assert!(parse_response(raw, Url::parse("http://test/").unwrap()).is_err());
}

#[test]
fn informational_response_is_skipped() {
    let (base, _) = spawn_server(|mut stream| {
        read_request(&mut stream);
        respond(&mut stream, b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
    });
    let response = Client::new().get(&url(&base, "/")).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "done");
}

#[test]
fn keep_alive_reuses_one_connection() {
    let (base, connections) = spawn_server(|mut stream| {
        for _ in 0..2 {
            let request = read_request(&mut stream);
            assert!(request.contains("GET /first HTTP/1.1") || request.contains("GET /second HTTP/1.1"));
            respond(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
    });
    let mut client = Client::new();
    assert_eq!(client.get(&url(&base, "/first")).unwrap().text(), "ok");
    assert_eq!(client.get(&url(&base, "/second")).unwrap().text(), "ok");
    assert_eq!(connections.load(Ordering::SeqCst), 1);
}

#[test]
fn connection_close_evicts_pool_entry() {
    let (base, connections) = spawn_server(|mut stream| {
        read_request(&mut stream);
        respond(&mut stream, b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok");
    });
    let mut client = Client::new();
    assert!(client.get(&url(&base, "/one")).unwrap().is_ok());
    assert!(client.get(&url(&base, "/two")).unwrap().is_ok());
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

#[test]
fn stale_pooled_socket_is_retried_once() {
    let (base, connections) = spawn_server(|mut stream| {
        read_request(&mut stream);
        respond(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        // Server keeps the connection advertised open, then drops it.
    });
    let mut client = Client::new();
    assert_eq!(client.get(&url(&base, "/one")).unwrap().text(), "ok");
    thread::sleep(Duration::from_millis(20));
    assert_eq!(client.get(&url(&base, "/two")).unwrap().text(), "ok");
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

#[test]
fn close_clears_keep_alive_pool() {
    let (base, connections) = spawn_server(|mut stream| {
        read_request(&mut stream);
        respond(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    });
    let mut client = Client::new();
    assert_eq!(client.get(&url(&base, "/one")).unwrap().text(), "ok");
    client.close();
    assert_eq!(client.get(&url(&base, "/two")).unwrap().text(), "ok");
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

#[test]
fn cookies_respect_domain_path_secure_and_expiry() {
    let (base, connections) = spawn_server(|mut stream| {
        let first = read_request(&mut stream);
        if first.contains("GET /login") {
            respond(&mut stream, concat!(
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n",
                "Set-Cookie: session=abc; Domain=127.0.0.1; Path=/app; Max-Age=60\r\n",
                "Set-Cookie: secret=xyz; Secure\r\n",
                "Set-Cookie: gone=1; Max-Age=0\r\n\r\nok"
            ).as_bytes());
        } else {
            let cookie = first.lines().find_map(|line| {
                line.strip_prefix("Cookie:").map(|v| v.trim().to_string())
            }).unwrap_or_default();
            let body = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", cookie.len(), cookie);
            respond(&mut stream, body.as_bytes());
        }
    });
    let mut client = Client::new();
    assert!(client.get(&url(&base, "/login")).unwrap().is_ok());
    let echoed = client.get(&url(&base, "/app/page")).unwrap().text();
    assert!(echoed.contains("session=abc"), "cookie header was {echoed:?}");
    assert!(!echoed.contains("secret"));
    assert!(!echoed.contains("gone"));
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

#[test]
fn redirect_303_switches_to_get() {
    let (base, connections) = spawn_server(|mut stream| {
        let first = read_request(&mut stream);
        if first.starts_with("POST /submit") {
            respond(&mut stream, b"HTTP/1.1 303 See Other\r\nLocation: /done\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        } else {
            assert!(first.starts_with("GET /done"), "unexpected request: {first:?}");
            respond(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone");
        }
    });
    let mut client = Client::new();
    let mut request = Request::get(&url(&base, "/submit")).unwrap();
    request.method = "POST".into();
    request.body = b"payload".to_vec();
    assert_eq!(client.request(request).unwrap().text(), "done");
    assert_eq!(connections.load(Ordering::SeqCst), 2);
}

#[test]
fn redirect_loop_is_bounded() {
    let (base, _) = spawn_server(|mut stream| {
        loop {
            let request = read_request(&mut stream);
            if request.is_empty() { break; }
            respond(&mut stream, b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
            break;
        }
    });
    let mut client = Client::new();
    client.max_redirects = 3;
    assert!(matches!(client.get(&url(&base, "/loop")), Err(ferrum_http::HttpError::TooManyRedirects)));
}

#[test]
fn timeout_aborts_slow_response() {
    let (base, _) = spawn_server(|mut stream| {
        read_request(&mut stream);
        thread::sleep(Duration::from_millis(700));
        respond(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    });
    let client = Client::new().with_timeout(Duration::from_millis(150));
    let mut client = client;
    let started = Instant::now();
    assert!(client.get(&url(&base, "/slow")).is_err());
    assert!(started.elapsed() < Duration::from_secs(1), "timeout took {:?}", started.elapsed());
}

#[test]
fn truncated_content_length_is_an_error() {
    let (base, _) = spawn_server(|mut stream| {
        read_request(&mut stream);
        respond(&mut stream, b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nshort");
    });
    let mut client = Client::new().with_timeout(Duration::from_millis(400));
    assert!(client.get(&url(&base, "/truncated")).is_err());
}
