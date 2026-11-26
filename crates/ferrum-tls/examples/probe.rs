use std::io::{Read, Write};
use ferrum_tls::{TlsConfig, TlsStream};

fn main() {
    let target = std::env::args().nth(1).unwrap_or_else(|| "example.com".into());
    let (host, port) = match target.split_once(':') { Some((h, p)) => (h.to_string(), p.parse().unwrap_or(443)), None => (target, 443) };
    let mut cfg = TlsConfig::default();
    if std::env::args().any(|a| a == "--insecure") { cfg.verify_certificates = false; }
    match TlsStream::connect(&host, port, &cfg) {
        Ok(mut s) => {
            let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Ferrum/0.1\r\nConnection: close\r\nAccept: */*\r\n\r\n");
            s.write_all(req.as_bytes()).unwrap();
            let mut out = Vec::new();
            let n = match s.read_to_end(&mut out) { Ok(n) => n, Err(e) => { eprintln!("read error: {e}"); 0 } };
            eprintln!("read {n} bytes");
            println!("{}", String::from_utf8_lossy(&out[..out.len().min(1200)]));
        }
        Err(e) => { eprintln!("connect failed: {e}"); std::process::exit(1); }
    }
}
