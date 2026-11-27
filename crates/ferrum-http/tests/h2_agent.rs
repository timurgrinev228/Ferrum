//! Section G: HTTP/2 framing, HPACK, multiplexing, flow control and push.
//! Recorded-frame fixtures plus a loopback synthetic h2 server. No external crates.

#[path = "../src/h2.rs"]
mod h2;

use h2::*;
use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    s.as_bytes()
        .chunks_exact(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}

fn frames_from(bytes: &[u8], skip: usize) -> Vec<Frame> {
    let mut cursor = Cursor::new(&bytes[skip..]);
    let mut out = Vec::new();
    while cursor.position() < (bytes.len() - skip) as u64 {
        out.push(Frame::read(&mut cursor).unwrap());
    }
    out
}

fn h(name: &str, value: &str) -> Header { (name.to_string(), value.to_string()) }

#[test]
fn preface_and_initial_settings() {
    let mut conn = H2Connection::new(MemoryTransport::new(Vec::new()));
    conn.connect().unwrap();
    let written = conn.transport().written().to_vec();
    assert_eq!(&written[..24], CLIENT_PREFACE);
    let frame = Frame::from_bytes(&written[24..]).unwrap();
    assert_eq!(frame.ty, FRAME_SETTINGS);
    assert_eq!(frame.stream_id, 0);
    assert_eq!(Settings::decode(&frame.payload).unwrap(), Settings::default());
    assert_eq!(select_h2_alpn(&[b"http/1.1", ALPN_H2]), Some(ALPN_H2));
    // peer SETTINGS ACK has not arrived yet
    assert!(!conn.is_handshake_done());
}

#[test]
fn frame_header_roundtrip_and_limits() {
    let frame = Frame::new(FRAME_HEADERS, FLAG_END_HEADERS, 3, vec![1, 2, 3]);
    let bytes = frame.encode();
    assert_eq!(bytes.len(), 12);
    assert_eq!(bytes[3], FRAME_HEADERS);
    assert_eq!(Frame::from_bytes(&bytes).unwrap(), frame);
    let mut cursor = Cursor::new(bytes);
    assert_eq!(Frame::read(&mut cursor).unwrap(), frame);
    assert!(Frame::read(&mut cursor).is_err());
    // declared length 0x1000000 is beyond the 24-bit frame limit
    assert!(Frame::parse(&[0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0]).is_err());
    assert!(Frame::parse(&[0, 0, 1, 0, 0, 0, 0, 0, 1]).is_err());
}

#[test]
fn hpack_static_and_literal_vectors() {
    let mut dec = hpack::Decoder::new(4096);
    assert_eq!(dec.decode(&hex("82")).unwrap(), vec![h(":method", "GET")]);
    assert_eq!(
        dec.decode(&hex("040c 2f73 616d 706c 652f 7061 7468")).unwrap(),
        vec![h(":path", "/sample/path")]
    );
    assert_eq!(
        dec.decode(&hex("1008 7061 7373 776f 7264 0673 6563 7265 74")).unwrap(),
        vec![h("password", "secret")]
    );
    assert_eq!(dec.table_len(), 0, "without-indexing forms must not touch the table");

    let mut dec = hpack::Decoder::new(4096);
    let first = dec.decode(&hex("8286 8441 0f77 7777 2e65 7861 6d70 6c65 2e63 6f6d")).unwrap();
    assert_eq!(first, vec![
        h(":method", "GET"), h(":scheme", "http"), h(":path", "/"), h(":authority", "www.example.com")
    ]);
    let second = dec.decode(&hex("8286 84be 5808 6e6f 2d63 6163 6865")).unwrap();
    assert_eq!(second[4], h("cache-control", "no-cache"));
    assert_eq!(dec.table_len(), 2);
    assert_eq!(dec.decode(&hex("bf")).unwrap(), vec![h(":authority", "www.example.com")]);
}

#[test]
fn huffman_rfc_vector() {
    let encoded = hex("f1e3 c2e5 f23a 6ba0 ab90 f4ff");
    assert_eq!(huffman_decode(&encoded).unwrap(), b"www.example.com");
    assert_eq!(huffman_encode(b"www.example.com"), encoded);
    assert_eq!(huffman_decode(&hex("a8eb 1064 9cbf")).unwrap(), b"no-cache");
    assert!(huffman_decode(&hex("ffffff")).is_err()); // EOS / overlong padding
    assert!(huffman_decode(&hex("00")).is_err()); // padding is not an EOS prefix
}

#[test]
fn hpack_dynamic_table_and_size_update() {
    let mut enc = hpack::Encoder::new();
    enc.set_huffman(false);
    let headers = vec![
        h(":method", "GET"), h(":scheme", "https"),
        h(":path", "/custom"), h(":authority", "example.test"),
        h("x-token", "alpha"),
    ];
    let first = enc.encode(&headers);
    let mut dec = hpack::Decoder::new(4096);
    assert_eq!(dec.decode(&first).unwrap(), headers);
    assert_eq!(dec.table_len(), 3);
    let second = enc.encode(&headers);
    assert!(second.len() < first.len(), "second block should use dynamic indexes");
    assert_eq!(dec.decode(&second).unwrap(), headers);

    enc.set_max_size(64);
    let third = enc.encode(&headers);
    assert_ne!(third[0] & 0x20, 0, "expected dynamic table size update");
    assert_eq!(dec.decode(&third).unwrap(), headers);
    assert_eq!(dec.table_len(), 1);
    assert_eq!(dec.table_size(), 44);
}

#[test]
fn recorded_control_frames() {
    let settings = Settings { header_table_size: 1024, initial_window_size: 1000, ..Settings::default() };
    let mut bytes = settings.frame().encode();
    bytes.extend(Frame::new(FRAME_PING, 0, 0, hex("0102030405060708")).encode());
    bytes.extend(Frame::new(FRAME_WINDOW_UPDATE, 0, 0, hex("0000000100000010")).encode());
    bytes.extend(Frame::new(FRAME_RST_STREAM, 0, 1, 8u32.to_be_bytes().to_vec()).encode());
    bytes.extend(Frame::new(FRAME_GOAWAY, 0, 0, hex("000000010000000264646f6e65")).encode());
    let mut conn = H2Connection::new(MemoryTransport::new(bytes));
    conn.connect().unwrap();

    assert!(matches!(conn.recv_frame().unwrap(), H2Event::Settings { settings: s } if s.header_table_size == 1024));
    assert_eq!(conn.peer_settings().max_frame_size, DEFAULT_MAX_FRAME_SIZE);
    assert_eq!(conn.connection_send_window(), 1000);
    let written = conn.transport().written().to_vec();
    let ack = Frame::from_bytes(&written[24 + 45..]).unwrap();
    assert_eq!(ack.ty, FRAME_SETTINGS);
    assert_ne!(ack.flags & FLAG_ACK, 0);

    assert!(matches!(conn.recv_frame().unwrap(), H2Event::Ping { .. }));
    let written = conn.transport().written().to_vec();
    let pong = frames_from(&written, 24 + 45).pop().unwrap();
    assert_eq!(pong.ty, FRAME_PING);
    assert_ne!(pong.flags & FLAG_ACK, 0);

    assert!(matches!(conn.recv_frame().unwrap(), H2Event::WindowUpdate { stream_id: 0, increment: 16 }));
    assert!(matches!(conn.recv_frame().unwrap(), H2Event::StreamReset { stream_id: 1, error_code: 8 }));
    assert!(matches!(conn.recv_frame().unwrap(), H2Event::GoAway { last_stream_id: 1, error_code: 2, .. }));
    assert!(conn.is_goaway());
}

#[test]
fn recorded_headers_with_continuation_and_data() {
    let mut enc = hpack::Encoder::new();
    let block = enc.encode(&[h(":status", "200"), h("content-type", "text/plain")]);
    let split = block.len() / 2;
    let mut bytes = Frame::new(FRAME_HEADERS, 0, 1, block[..split].to_vec()).encode();
    bytes.extend(Frame::new(FRAME_CONTINUATION, FLAG_END_HEADERS, 1, block[split..].to_vec()).encode());
    bytes.extend(Frame::new(FRAME_DATA, FLAG_END_STREAM, 1, b"payload".to_vec()).encode());

    let mut conn = H2Connection::new(MemoryTransport::new(bytes));
    assert!(matches!(conn.recv_frame().unwrap(), H2Event::HeaderFragment { stream_id: 1 }));
    match conn.recv_frame().unwrap() {
        H2Event::ResponseHeaders { stream_id, status, .. } => { assert_eq!(stream_id, 1); assert_eq!(status, 200); }
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(conn.recv_frame().unwrap(), H2Event::Data { stream_id: 1, .. }));
    let stream = conn.stream(1).unwrap();
    assert_eq!(stream.body, b"payload");
    assert_eq!(stream.state, StreamState::Closed);
    let events = conn.drain_events();
    assert!(events.iter().any(|e| matches!(e, H2Event::StreamComplete { response, .. } if response.text() == "payload")));
}

#[test]
fn recorded_push_promise_creates_reserved_stream() {
    let mut enc = hpack::Encoder::new();
    let mut block = 2u32.to_be_bytes().to_vec();
    block.extend(enc.encode(&[
        h(":method", "GET"), h(":scheme", "https"),
        h(":authority", "push.test"), h(":path", "/pushed"),
    ]));
    let bytes = Frame::new(FRAME_PUSH_PROMISE, FLAG_END_HEADERS, 1, block).encode();
    let mut conn = H2Connection::new(MemoryTransport::new(bytes));
    match conn.recv_frame().unwrap() {
        H2Event::PushPromise { stream_id, promised_stream_id, headers } => {
            assert_eq!(stream_id, 1);
            assert_eq!(promised_stream_id, 2);
            assert_eq!(header_value(&headers, ":path"), Some("/pushed"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(conn.stream(2).unwrap().state, StreamState::ReservedRemote);
    assert_eq!(conn.stream(2).unwrap().promised_by, Some(1));
}

#[test]
fn flow_control_windows_and_frame_fragmentation() {
    let settings = Settings { initial_window_size: 16, ..Settings::default() };
    let mut conn = H2Connection::new(MemoryTransport::new(settings.frame().encode()));
    conn.connect().unwrap();
    assert!(matches!(conn.recv_frame().unwrap(), H2Event::Settings { .. }));
    assert_eq!(conn.connection_send_window(), 16);

    let id = conn.submit_request("POST", "https", "x.test", "/", &[], b"abcdefghijklmnop", None).unwrap();
    assert_eq!(id, 1);
    assert_eq!(conn.send_window(id), Some(0));
    assert!(conn.send_data(id, b"x", false).is_err());

    let mut inc = vec![0u8; 4];
    inc.extend_from_slice(&16u32.to_be_bytes());
    conn.handle_frame(Frame::new(FRAME_WINDOW_UPDATE, 0, id, inc.clone())).unwrap();
    conn.handle_frame(Frame::new(FRAME_WINDOW_UPDATE, 0, 0, inc)).unwrap();
    assert_eq!(conn.send_window(id), Some(16));

    // 20 KB body must be split into multiple DATA frames of at most 16 KB.
    let mut grant = vec![0u8; 4];
    grant.extend_from_slice(&40_000u32.to_be_bytes());
    conn.handle_frame(Frame::new(FRAME_WINDOW_UPDATE, 0, id, grant.clone())).unwrap();
    conn.handle_frame(Frame::new(FRAME_WINDOW_UPDATE, 0, 0, grant)).unwrap();
    let big = vec![b'z'; 20_000];
    conn.send_data(id, &big, true).unwrap();
    let written = conn.transport().written().to_vec();
    let frames = frames_from(&written, 24);
    let data: Vec<&Frame> = frames.iter().filter(|f| f.ty == FRAME_DATA).collect();
    assert!(data.len() >= 2);
    assert!(data.iter().all(|f| f.payload.len() <= DEFAULT_MAX_FRAME_SIZE as usize));
    let body: Vec<u8> = data.iter().flat_map(|f| f.payload.iter().copied()).collect();
    assert_eq!(body.len(), 16 + big.len());
    assert_eq!(body, b"abcdefghijklmnop".iter().chain(big.iter()).copied().collect::<Vec<u8>>());
    assert_eq!(conn.stream(id).unwrap().state, StreamState::HalfClosedLocal);
}

#[test]
fn multiplexed_streams_and_priorities() {
    let mut conn = H2Connection::new(MemoryTransport::new(Vec::new()));
    conn.connect().unwrap();
    let priority = Priority { exclusive: false, stream_dependency: 0, weight: 32 };
    let id1 = conn.submit_request("GET", "https", "a.test", "/one", &[], b"", Some(priority)).unwrap();
    let id3 = conn.submit_request("GET", "https", "a.test", "/two", &[h("x-test", "yes")], b"", None).unwrap();
    assert_eq!((id1, id3), (1, 3));
    assert_eq!(conn.stream(id1).unwrap().priority, priority);
    conn.send_priority(id3, Priority { weight: 64, ..Priority::default() }).unwrap();
    assert_eq!(conn.stream(id3).unwrap().priority.weight, 64);

    let written = conn.transport().written().to_vec();
    let frames = frames_from(&written, 24);
    let headers: Vec<&Frame> = frames.iter().filter(|f| f.ty == FRAME_HEADERS).collect();
    assert_eq!(headers.len(), 2);
    assert_eq!(headers[0].stream_id, 1);
    assert_eq!(headers[1].stream_id, 3);
    assert_ne!(headers[0].flags & FLAG_PRIORITY, 0);
    assert_eq!(headers[0].payload[..5], priority.encode()[..]);
    assert_ne!(headers[0].flags & FLAG_END_STREAM, 0);
    let last = frames.last().unwrap();
    assert_eq!(last.ty, FRAME_PRIORITY);
    assert_eq!(last.payload[4], 64);
}

fn spawn_h2_server() -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut preface = [0u8; 24];
        stream.read_exact(&mut preface).unwrap();
        assert_eq!(&preface, CLIENT_PREFACE);
        let settings = Frame::read(&mut stream).unwrap();
        assert_eq!(settings.ty, FRAME_SETTINGS);

        let mut enc = hpack::Encoder::new();
        stream.write_all(&Settings::default().frame().encode()).unwrap();
        stream.write_all(&Settings::ack_frame().encode()).unwrap();
        stream.flush().unwrap();

        let mut responded = std::collections::BTreeSet::new();
        let mut pushed = false;
        for _ in 0..12 {
            let frame = match Frame::read(&mut stream) { Ok(f) => f, Err(_) => break };
            match frame.ty {
                FRAME_HEADERS => {
                    let id = frame.stream_id;
                    if id == 1 && !pushed {
                        let mut block = 2u32.to_be_bytes().to_vec();
                        block.extend(enc.encode(&[
                            h(":method", "GET"), h(":scheme", "https"),
                            h(":authority", "push.test"), h(":path", "/pushed"),
                        ]));
                        stream.write_all(&Frame::new(FRAME_PUSH_PROMISE, FLAG_END_HEADERS, id, block).encode()).unwrap();
                        pushed = true;
                    }
                    if !responded.contains(&id) {
                        responded.insert(id);
                        let block = enc.encode(&[h(":status", "200"), h("content-type", "text/plain")]);
                        stream.write_all(&Frame::new(FRAME_HEADERS, FLAG_END_HEADERS, id, block).encode()).unwrap();
                        let body = format!("hello-{id}").into_bytes();
                        stream.write_all(&Frame::new(FRAME_DATA, FLAG_END_STREAM, id, body).encode()).unwrap();
                        stream.flush().unwrap();
                    }
                }
                FRAME_PING => {
                    stream.write_all(&Frame::new(FRAME_PING, FLAG_ACK, 0, frame.payload).encode()).unwrap();
                    stream.flush().unwrap();
                }
                FRAME_GOAWAY => break,
                _ => {}
            }
        }
    });
    (addr.to_string(), handle)
}

#[test]
fn loopback_synthetic_server() {
    let (addr, server) = spawn_h2_server();
    let stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut conn = H2Connection::new(stream);
    conn.connect().unwrap();

    let id1 = conn.submit_request("GET", "https", "example.test", "/one", &[], b"", None).unwrap();
    let id3 = conn.submit_request("GET", "https", "example.test", "/two", &[h("x-test", "yes")], b"", None).unwrap();
    let first = conn.recv_response(id1, 32).unwrap();
    let second = conn.recv_response(id3, 32).unwrap();
    assert_eq!(first.status, 200);
    assert_eq!(first.header("content-type"), Some("text/plain"));
    assert_eq!(first.text(), "hello-1");
    assert_eq!(second.text(), "hello-3");
    assert!(conn.stream(2).is_some(), "server push must create stream 2");

    conn.send_ping([9, 8, 7, 6, 5, 4, 3, 2]).unwrap();
    loop {
        match conn.recv_frame().unwrap() {
            H2Event::PingAck => break,
            _ => {}
        }
    }
    conn.send_goaway(id3, 0, b"done").unwrap();
    server.join().unwrap();
}
