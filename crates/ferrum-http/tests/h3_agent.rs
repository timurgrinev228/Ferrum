//! Section H agent tests: synthetic QUIC packets/frames, QPACK, flow control,
//! loss recovery and a loopback HTTP/3 exchange. The module is included by
//! path so these tests run before agent F adds `pub mod h3;` to `lib.rs`.

#[path = "../src/h3.rs"]
mod h3;

use std::net::SocketAddr;
use std::time::Instant;

use h3::*;

fn addr(s: &str) -> SocketAddr { s.parse().unwrap() }

fn pair() -> (H3Connection, H3Connection) {
    let mut client = H3Connection::bind(addr("127.0.0.1:0"), CongestionAlgorithm::Cubic).unwrap();
    let mut server = H3Connection::bind(addr("127.0.0.1:0"), CongestionAlgorithm::Reno).unwrap();
    let secrets = QuicSecrets { one_rtt: Some([0x5a; 32]), ..Default::default() };
    client.install_secrets(secrets.clone());
    server.install_secrets(secrets);
    let server_addr = server.local_addr().unwrap();
    let client_addr = client.local_addr().unwrap();
    client.connect(server_addr);
    server.connect(client_addr);
    (client, server)
}

#[test]
fn varint_roundtrip() {
    for v in [0, 1, 0x3f, 0x40, 0x3fff, 0x4000, 0x3fff_ffff, 0x4000_0000, 0x3fff_ffff_ffff_ffff] {
        let e = encode_varint(v);
        let (d, n) = decode_varint(&e).unwrap();
        assert_eq!(d, v);
        assert_eq!(n, e.len());
    }
    assert!(decode_varint(&[0x80, 0x01]).is_err());
}

#[test]
fn packet_number_decode_wrap() {
    // Forward wrap: largest low bits are near the top of the window.
    assert_eq!(decode_packet_number(0x01, 1, 0xfe), 0x101);
    // Backward wrap: truncated value is above the largest window.
    assert_eq!(decode_packet_number(0xfe, 1, 0x101), 0x0fe);
    assert_eq!(decode_packet_number(0x12ab, 2, 0x1200), 0x12ab);
}

#[test]
fn long_header_pn_encryption_roundtrip() {
    let secret = [0x11; 32];
    for alg in [AeadAlgorithm::Aes128Gcm, AeadAlgorithm::ChaCha20Poly1305] {
        let keys = QuicKeys::derive(&secret, alg);
        let frames = encode_quic_frame(&QuicFrame::Stream {
            id: 4, offset: 0, fin: true, data: b"quic payload".to_vec(),
        });
        let header = PacketHeader::Long {
            ty: PacketType::Handshake,
            version: QUIC_VERSION_1,
            dcid: vec![1, 2, 3, 4],
            scid: vec![9, 8, 7],
            token: vec![0xde, 0xad],
            pn: 0x1234,
            pn_len: 2,
        };
        let packet = encode_packet(&header, &frames, &keys).unwrap();
        let (decoded_header, decoded_frames) = decode_packet(&packet, &keys, 0).unwrap();
        assert_eq!(decoded_header, header);
        assert_eq!(decoded_frames, frames);
        assert_eq!(decoded_header.pn(), 0x1234);

        let mut tampered = packet.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decode_packet(&tampered, &keys, 0).is_err());
    }
}

#[test]
fn short_header_roundtrip() {
    let keys = QuicKeys::derive(&[0x22; 32], AeadAlgorithm::Aes128Gcm);
    let frames = encode_quic_frame(&QuicFrame::Ping);
    let header = PacketHeader::Short {
        dcid: (0..8).map(|i| i).collect(),
        pn: 0x0102_0304,
        pn_len: 4,
    };
    let packet = encode_packet(&header, &frames, &keys).unwrap();
    let (decoded, payload) = decode_packet(&packet, &keys, 0).unwrap();
    assert_eq!(decoded, header);
    let decoded_frames = decode_quic_frames(&payload).unwrap();
    assert!(decoded_frames.contains(&QuicFrame::Ping));
}

#[test]
fn quic_frames_roundtrip() {
    let frames = vec![
        QuicFrame::Padding,
        QuicFrame::Ping,
        QuicFrame::Ack { largest: 42, delay: 7, ranges: vec![(0, 3), (5, 2)] },
        QuicFrame::Crypto { offset: 0, data: b"client hello".to_vec() },
        QuicFrame::Stream { id: 0, offset: 11, fin: true, data: b"body".to_vec() },
        QuicFrame::MaxData(1 << 20),
        QuicFrame::MaxStreamData { id: 4, limit: 64 },
        QuicFrame::MaxStreams { bidirectional: true, limit: 100 },
        QuicFrame::MaxStreams { bidirectional: false, limit: 3 },
        QuicFrame::DataBlocked(10),
        QuicFrame::StreamDataBlocked { id: 4, limit: 10 },
        QuicFrame::ConnectionClose { code: 0x0a, reason: b"bye".to_vec() },
        QuicFrame::HandshakeDone,
    ];
    let mut bytes = Vec::new();
    for f in &frames { bytes.extend_from_slice(&encode_quic_frame(f)); }
    let decoded = decode_quic_frames(&bytes).unwrap();
    assert_eq!(decoded, frames);
}

#[test]
fn h3_frames_roundtrip() {
    let frames = vec![
        H3Frame::Headers(vec![1, 2, 3]),
        H3Frame::Data(b"payload".to_vec()),
        H3Frame::Settings(vec![(0x01, 4096), (0x02, 100)]),
        H3Frame::CancelPush(2),
        H3Frame::PushPromise { push_id: 3, field_section: vec![9, 9] },
        H3Frame::GoAway(7),
        H3Frame::MaxPushId(11),
    ];
    let mut bytes = Vec::new();
    for f in &frames { bytes.extend_from_slice(&encode_h3_frame(f)); }
    assert_eq!(decode_h3_frames(&bytes).unwrap(), frames);
}

#[test]
fn qpack_static_and_dynamic_roundtrip() {
    let fields = vec![
        (":method".to_string(), "GET".to_string()),
        (":path".to_string(), "/index.html".to_string()),
        ("content-type".to_string(), "text/plain".to_string()),
        ("x-custom".to_string(), "value".to_string()),
    ];
    let mut encoder = Qpack::new();
    let block = encoder.encode_field_section(&fields);
    let decoder = Qpack::new();
    assert_eq!(decoder.decode_field_section(&block).unwrap(), fields);

    encoder.set_max_capacity(2048);
    encoder.set_capacity(1024).unwrap();
    assert_eq!(encoder.insert("x-token", "abc").unwrap(), 0);
    assert_eq!(encoder.insert("x-token", "def").unwrap(), 1);
    let mut decoder = Qpack::new();
    decoder.set_max_capacity(2048);
    decoder.feed_encoder_stream(&encoder.encoder_stream).unwrap();
    assert_eq!(decoder.insert_count, 2);
    assert_eq!(decoder.entries.len(), 2);
    assert_eq!(decoder.entries[0].1, "def");
    decoder.acknowledge_inserts(2);
    encoder.feed_decoder_stream(&decoder.decoder_stream).unwrap();
    assert_eq!(encoder.known_received, 2);

    let dynamic = encoder.encode_field_section(&fields);
    assert_eq!(decoder.decode_field_section(&dynamic).unwrap(), fields);
}

#[test]
fn flow_control_limits_and_updates() {
    let mut flow = FlowControl::default();
    flow.max_data = 150;
    assert!(flow.can_send(0, 100));
    flow.on_send(0, 100);
    assert!(!flow.can_send(0, 1001));
    flow.stream_limits.insert(0, 120);
    assert!(flow.can_send(0, 20));
    assert!(!flow.can_send(0, 21));

    flow.recv_max = 100;
    flow.update_threshold = 50;
    let updates = flow.on_receive(4, 0, 64);
    assert!(updates.iter().any(|f| matches!(f, QuicFrame::MaxData(_))));
}

#[test]
fn congestion_reno_and_cubic() {
    let now = Instant::now();
    let mut reno = Congestion::new(CongestionAlgorithm::Reno);
    let before = reno.cwnd;
    reno.on_send(2000, now);
    reno.on_loss(now);
    assert!(reno.cwnd < before);
    assert_eq!(reno.bytes_in_flight, 2000);
    reno.on_ack(2000, now);
    assert_eq!(reno.bytes_in_flight, 0);

    let mut cubic = Congestion::new(CongestionAlgorithm::Cubic);
    let before = cubic.cwnd;
    cubic.on_send(1000, now);
    cubic.on_loss(now);
    assert!(cubic.cwnd < before);
    cubic.on_ack(1000, now);
    assert!(cubic.cwnd > 0);
}

#[test]
fn retransmission_on_ack_loss() {
    let (mut client, mut server) = pair();
    client.send_goaway(7).unwrap();
    assert!(server.poll().iter().any(|e| matches!(e, H3Event::GoAway { push_id: 7 })));
    server.send_settings(vec![(0x01, 1024)]).unwrap();
    let _ = client.poll();

    client.send_goaway(8).unwrap();
    client.send_goaway(9).unwrap();
    assert_eq!(server.poll().len(), 2);

    // Acknowledge only packet 2; packets 0 and 1 are declared lost.
    server.send_frames(EncryptionLevel::OneRtt, vec![QuicFrame::Ack {
        largest: 2, delay: 0, ranges: vec![(0, 1)],
    }]).unwrap();
    client.recv_packet().unwrap();
    assert!(client.tx_pn >= 4, "lost packet must be retransmitted");
}

#[test]
fn zero_rtt_early_data_rejected_and_replayed() {
    let mut c = H3Connection::bind(addr("127.0.0.1:0"), CongestionAlgorithm::Reno).unwrap();
    let secrets = QuicSecrets {
        early: Some([0x77; 32]),
        one_rtt: Some([0x88; 32]),
        ..Default::default()
    };
    c.install_secrets(secrets);
    c.connect(addr("127.0.0.1:9"));
    c.send_early_data(0, b"early".to_vec()).unwrap();
    let replayed = c.on_handshake_done().unwrap();
    assert_eq!(replayed, 1);
    assert!(c.early_rejected);
    assert!(c.early_data_pending.is_empty());
}

#[test]
fn loopback_h3_request_response() {
    let (mut client, mut server) = pair();
    let headers = vec![
        (":method".to_string(), "GET".to_string()),
        (":path".to_string(), "/".to_string()),
        ("host".to_string(), "example.test".to_string()),
    ];
    client.send_request(0, &headers, None).unwrap();
    let events = server.poll();
    let got = events.iter().find_map(|e| match e {
        H3Event::Headers { fields, .. } => Some(fields.clone()),
        _ => None,
    }).expect("server must receive HEADERS");
    assert_eq!(got, headers);

    server.send_frames(EncryptionLevel::OneRtt, vec![QuicFrame::Stream {
        id: 0, offset: 0, fin: true,
        data: encode_h3_frame(&H3Frame::Data(b"ok".to_vec())),
    }]).unwrap();
    let events = client.poll();
    let body = events.iter().find_map(|e| match e {
        H3Event::Data { data, .. } => Some(data.clone()),
        _ => None,
    }).expect("client must receive DATA");
    assert_eq!(body, b"ok");
}

