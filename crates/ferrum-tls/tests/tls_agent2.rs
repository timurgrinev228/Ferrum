//! TLS 1.3 integration vectors for ferrum-tls.
//!
//! Every handshake is driven by an in-process scripted server bound to
//! 127.0.0.1 only. No external network, no real certificates, no real peers.
//! The recorded leaf certificate and RSA private exponent below belong to a
//! disposable test key generated for these vectors; certificate chain
//! verification is deliberately disabled in the client config.
//!
//! PSK resumption is covered end-to-end: a ticket from NewSessionTicket is
//! cached by the client, offered as a binder on the next connection, and the
//! scripted server selects it in a certificate-free resumed handshake.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use ferrum_crypto::bigint::Big;
use ferrum_crypto::encoding::hex_decode;
use ferrum_crypto::kdf::{self, hmac_sha256};
use ferrum_crypto::rsa::{RsaPublicKey, sha256_digest_info};
use ferrum_crypto::sha256::{Sha256, sha256};
use ferrum_crypto::x25519;
use ferrum_crypto::{AesGcm, ChaCha20Poly1305};
use ferrum_tls::{TlsConfig, TlsError, TlsStream};

// Recorded leaf certificate (DER, self-signed RSA-2048, CN=localhost).
const CERT_HEX: &str = "30820309308201f1a00302010202144da1055d1d43d4e3b0173ccfbce2e903bca3d91f300d06092a864886f70d01010b050030143112301006035504030c096c6f63616c686f7374301e170d3236313132373132313630365a170d3336313132343132313630365a30143112301006035504030c096c6f63616c686f737430820122300d06092a864886f70d01010105000382010f003082010a0282010100b4a32d9ba5d12b43fe013c48db042dfa90c48f43eee550df40e3030cb32ad3667342dac061a62793d25645929fef46b7443f85047ec065f38f2887995a28510b8d3a20c284afde2fc97eee6f98283da309eeff81ab20a85dcf9a701f545c3a662c1b433bdbf34014fe39a1b59a33e75065aeb84eba1386cfaa9c192f1c7eb2f073a3b1dcee28bdc7fa72e096603e879f475b2ad705dbf952f6322287ae5256ef0ac35763701379c5992169700a8f2772d4c7797913e0e2783758584f9bf8546dd8b8f016fe56e1e16027d994ec91a8f2e9005ab4a09e5df61f1987e2741c924ea0d8434c26927c5e6cbf662116a556dd903e2ac026d049358a738b950a2cbd710203010001a3533051301d0603551d0e0416041429d021bd1cb587835deff2cacf34d0c710c1e9a8301f0603551d2304183016801429d021bd1cb587835deff2cacf34d0c710c1e9a8300f0603551d130101ff040530030101ff300d06092a864886f70d01010b050003820101000a5cfa284ecb3f6420d63422d92776707298a7ef9ddc64f3ac763c9c81cb12a4b70ed396bf019508a20cce8a8bdbfe5686b01a22d5e4c515e252aec41e8e21b8dd9f68a90ef4c823bd240a81c33da0787a6a95a93d201f06a79fc1248788006432c0c4f3a9f0fe3ef5c2f40d763660f8d9e382fd5ba4566e8be7ba469857e40cb315aa4e4dfd5c7a82bfd0eb9954165c6e90fad2d18103ab780c461f3846be9a2bfd359c1527f2bf00d867aa976934a23782d1dfb65d9ef4793cbd8bbc2df5bec80af60962d058b03597b5e6274be388b8ed510267b56d273c973a3eb0f951d7132bb020bfeede602788e84fa7bf42efdf00cc2c71562ba7ef48042dc2d23fd6";

// Private exponent of the recorded key, used only to sign CertificateVerify.
const RSA_D_HEX: &str = "01713515c34ce87ac63e25c852215629a43ac1871212f822942ecbd12fe4056491c284a319147dc7e71bc3b9f0377599d47c6a583717dba88669d52d530433e372f8f6167f7f34f7ae34ea7bef1bd1242a59e365da632c1cf5a19ec80d4120413d1469a4c2748e7c2c6c72df53901b06700d6550d19902d049252e694b21b2d587ad79cbfcb12c6fc1faa04021619f213f751b6463c75b0945804a7e7567189ab547254d84a58d9482aded32f3c3710a843f01b4b7c09717365fe78da5ac354134b4592badbf61293b7760c7f41c66f0bb2cdbed2b1902d986451ab61997da1a7baabcdc263456fd7258cad14dd935ffebbc3bbe94afe199bf91d6167208c62d";

const SERVER_SEED: [u8; 32] = [0x11; 32];
const SERVER_RANDOM: [u8; 32] = [0x42; 32];
const TICKET_IDENTITY: &[u8] = b"ferrum-tls-agent2-ticket";
const TICKET_NONCE: &[u8] = b"agent2-nonce";
const SUITE_AES: u16 = 0x1301;
const SUITE_CHACHA: u16 = 0x1303;

// ---------------------------------------------------------------------------
// TLS wire helpers (scripted server side)
// ---------------------------------------------------------------------------

fn h(s: &str) -> Vec<u8> { hex_decode(s).expect("valid hex") }

fn u16be(b: &[u8]) -> usize {
    u16::from_be_bytes([b[0], b[1]]) as usize
}

fn u24(v: usize) -> [u8; 3] {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

fn ext(typ: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn parse_extensions(data: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let typ = u16::from_be_bytes([rest[0], rest[1]]);
        let len = u16be(&rest[2..]);
        assert!(rest.len() >= 4 + len, "short extension vector");
        out.push((typ, &rest[4..4 + len]));
        rest = &rest[4 + len..];
    }
    assert!(rest.is_empty(), "trailing extension bytes");
    out
}

fn read_record(s: &mut TcpStream) -> (u8, Vec<u8>) {
    let mut h = [0u8; 5];
    s.read_exact(&mut h).unwrap();
    assert_eq!(h[1], 3, "bad record version in vector");
    let len = u16be(&h[3..]);
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).unwrap();
    (h[0], body)
}

fn write_record(s: &mut TcpStream, typ: u8, body: &[u8]) {
    let mut out = vec![typ, 3, 3, (body.len() >> 8) as u8, body.len() as u8];
    out.extend_from_slice(body);
    s.write_all(&out).unwrap();
}

fn handshake_msg(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![kind];
    out.extend_from_slice(&u24(body.len()));
    out.extend_from_slice(body);
    out
}

fn spawn_server<F>(f: F) -> (u16, thread::JoinHandle<()>)
where
    F: FnOnce(TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        f(s);
    });
    (port, handle)
}

fn test_config() -> TlsConfig {
    TlsConfig {
        verify_certificates: false, roots: Vec::new(), alpn: vec!["http/1.1".into()],
        pins: Vec::new(), early_data: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Recorded ClientHello / ServerHello vectors
// ---------------------------------------------------------------------------

fn read_client_hello(s: &mut TcpStream) -> Vec<u8> {
    let (typ, body) = read_record(s);
    assert_eq!(typ, 22, "expected ClientHello record");
    assert_eq!(body[0], 1, "expected handshake type 1");
    let n = ((body[1] as usize) << 16) | ((body[2] as usize) << 8) | body[3] as usize;
    assert_eq!(body.len(), 4 + n, "bad recorded ClientHello length");
    body[4..].to_vec()
}

/// Locks down the recorded shape of the client's ClientHello: TLS 1.3 suites,
/// X25519 key share, P-256/RSA signature schemes, TLS 1.3 versions, PSK modes
/// and ALPN. SNI is absent because the host is an IP literal. A trailing
/// pre_shared_key extension is expected once a ticket has been cached.
fn assert_recorded_client_hello(ch: &[u8]) {
    assert_eq!(&ch[..2], &[3, 3], "legacy_version");
    assert_eq!(ch[34], 32, "legacy_session_id length");
    assert_eq!(&ch[67..69], &[0, 4], "cipher suites length");
    assert_eq!(&ch[69..73], &[0x13, 1, 0x13, 3], "TLS 1.3 suites");
    assert_eq!(&ch[73..75], &[1, 0], "compression methods");
    let exts = client_extensions(ch);
    let types: Vec<u16> = exts.iter().map(|(t, _)| *t).collect();
    assert_eq!(&types[..7], &[10, 11, 51, 13, 43, 45, 16], "recorded extension order");
    assert!(
        types.len() == 7
            || (types.len() == 8 && types[7] == 41)
            || (types.len() == 9 && types[7] == 41 && types[8] == 42),
        "unexpected extensions: {types:?}",
    );
    assert!(exts.iter().any(|(t, v)| *t == 43 && *v == [4, 3, 4, 3, 3]));
    assert!(exts.iter().any(|(t, v)| *t == 45 && *v == [1, 1]));
    assert!(exts.iter().any(|(t, v)| *t == 16 && v.windows(9).any(|w| w == b"\x08http/1.1")));
}

fn client_extensions(ch: &[u8]) -> Vec<(u16, &[u8])> {
    let n = u16be(&ch[75..77]);
    parse_extensions(&ch[77..77 + n])
}

fn client_key_share(ch: &[u8]) -> [u8; 32] {
    let (_, v) = client_extensions(ch).into_iter().find(|(t, _)| *t == 51).unwrap();
    // ClientHello wraps the key_share list in a u16 length (ServerHello does not).
    assert_eq!(v.len(), 38);
    assert_eq!(u16be(&v[..2]), 36, "client key_share list length");
    assert_eq!(u16be(&v[2..4]), 0x001d, "x25519 group");
    assert_eq!(u16be(&v[4..6]), 32, "key length");
    let mut key = [0u8; 32];
    key.copy_from_slice(&v[6..38]);
    key
}

fn client_session_id(ch: &[u8]) -> &[u8] {
    let n = ch[34] as usize;
    &ch[35..35 + n]
}

/// Locate a ClientHello extension and return (data, offset of data in `ch`).
fn client_ext_with_offset<'a>(ch: &'a [u8], typ: u16) -> (&'a [u8], usize) {
    let total = u16be(&ch[75..77]);
    let mut pos = 77usize;
    let end = 77 + total;
    while pos + 4 <= end {
        let t = u16::from_be_bytes([ch[pos], ch[pos + 1]]);
        let len = u16be(&ch[pos + 2..]);
        assert!(pos + 4 + len <= end, "bad recorded extension length");
        if t == typ {
            return (&ch[pos + 4..pos + 4 + len], pos + 4);
        }
        pos += 4 + len;
    }
    panic!("extension {typ} missing from recorded ClientHello");
}

fn server_hello(suite: u16, server_public: &[u8; 32], session_id: &[u8], selected_psk: Option<u16>) -> Vec<u8> {
    let mut sh = Vec::new();
    sh.extend_from_slice(&[3, 3]);
    sh.extend_from_slice(&SERVER_RANDOM);
    sh.push(session_id.len() as u8);
    sh.extend_from_slice(session_id);
    sh.extend_from_slice(&suite.to_be_bytes());
    sh.push(0);
    let mut ks = Vec::new();
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(server_public);
    let mut exts = ext(51, &ks);
    if let Some(index) = selected_psk {
        exts.extend_from_slice(&ext(41, &index.to_be_bytes()));
    }
    sh.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    sh.extend_from_slice(&exts);
    sh
}

fn new_session_ticket_body(identity: &[u8], nonce: &[u8], max_early: Option<u32>) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&3600u32.to_be_bytes()); // lifetime
    body.extend_from_slice(&0u32.to_be_bytes()); // ticket_age_add
    body.push(nonce.len() as u8);
    body.extend_from_slice(nonce);
    body.extend_from_slice(&(identity.len() as u16).to_be_bytes());
    body.extend_from_slice(identity);
    match max_early {
        None => body.extend_from_slice(&[0, 0]),
        Some(size) => {
            let mut exts = ext(42, &size.to_be_bytes());
            body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
            body.append(&mut exts);
        }
    }
    body
}

fn resumed_ee_body(accept_early: bool) -> Vec<u8> {
    if !accept_early { return vec![0, 0]; }
    let mut exts = ext(42, &[]);
    let mut body = (exts.len() as u16).to_be_bytes().to_vec();
    body.append(&mut exts);
    body
}

// ---------------------------------------------------------------------------
// Transcript, traffic keys and CertificateVerify signing
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Transcript(Sha256);

impl Transcript {
    fn new() -> Self {
        Self(Sha256::new())
    }
    fn add(&mut self, kind: u8, body: &[u8]) {
        let n = body.len();
        self.0.update(&[kind, (n >> 16) as u8, (n >> 8) as u8, n as u8]);
        self.0.update(body);
    }
    fn hash(&self) -> [u8; 32] {
        self.0.clone().finish()
    }
}

#[derive(Clone)]
enum Cipher {
    Aes(AesGcm),
    ChaCha(ChaCha20Poly1305),
}

#[derive(Clone)]
struct TrafficKeys {
    suite: u16,
    cipher: Cipher,
    iv: [u8; 12],
    seq: u64,
    secret: Vec<u8>,
}

impl TrafficKeys {
    fn new(suite: u16, secret: &[u8]) -> Self {
        let key_len = if suite == SUITE_AES { 16 } else { 32 };
        let key = kdf::hkdf_expand_label(secret, "key", &[], key_len);
        let iv_raw = kdf::hkdf_expand_label(secret, "iv", &[], 12);
        let mut iv = [0u8; 12];
        iv.copy_from_slice(&iv_raw);
        let cipher = if suite == SUITE_AES {
            Cipher::Aes(AesGcm::new(&key).unwrap())
        } else {
            let mut k = [0u8; 32];
            k.copy_from_slice(&key);
            Cipher::ChaCha(ChaCha20Poly1305::new(&k))
        };
        Self { suite, cipher, iv, seq: 0, secret: secret.to_vec() }
    }

    fn rotate(&mut self) {
        let new = kdf::hkdf_expand_label(&self.secret, "traffic upd", &[], 32);
        *self = TrafficKeys::new(self.suite, &new);
    }

    fn nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        for i in 0..8 {
            n[4 + i] ^= (self.seq >> (56 - 8 * i)) as u8;
        }
        n
    }

    fn aad(&self, pt_len: usize) -> [u8; 5] {
        [23, 3, 3, (pt_len >> 8) as u8, pt_len as u8]
    }

    fn seal(&mut self, pt: &[u8]) -> Vec<u8> {
        let aad = self.aad(pt.len() + 16);
        let nonce = self.nonce();
        let (ct, tag) = match &self.cipher {
            Cipher::Aes(a) => {
                let mut tag = [0u8; 16];
                let ct = a.encrypt(&nonce, &aad, pt, &mut tag);
                (ct, tag.to_vec())
            }
            Cipher::ChaCha(c) => {
                let mut tag = [0u8; 16];
                let ct = c.encrypt(&nonce, &aad, pt, &mut tag);
                (ct, tag.to_vec())
            }
        };
        self.seq += 1;
        [ct, tag].concat()
    }

    fn open(&mut self, ct: &[u8]) -> Option<Vec<u8>> {
        if ct.len() < 16 {
            return None;
        }
        let aad = self.aad(ct.len());
        let nonce = self.nonce();
        let (body, tag) = ct.split_at(ct.len() - 16);
        let mut t = [0u8; 16];
        t.copy_from_slice(tag);
        let out = match &self.cipher {
            Cipher::Aes(a) => a.decrypt(&nonce, &aad, body, &t),
            Cipher::ChaCha(c) => c.decrypt(&nonce, &aad, body, &t),
        };
        if out.is_some() {
            self.seq += 1;
        }
        out
    }

    fn finished_key(&self) -> Vec<u8> {
        kdf::hkdf_expand_label(&self.secret, "finished", &[], 32)
    }
}

fn cert_der() -> Vec<u8> {
    hex_decode(CERT_HEX).unwrap()
}

fn certificate_body(cert: &[u8]) -> Vec<u8> {
    let mut entry = u24(cert.len()).to_vec();
    entry.extend_from_slice(cert);
    entry.extend_from_slice(&[0, 0]);
    let mut body = vec![0u8];
    body.extend_from_slice(&u24(entry.len()));
    body.extend_from_slice(&entry);
    body
}

fn cv_signed_message(transcript_hash: &[u8]) -> Vec<u8> {
    let mut msg = vec![0x20u8; 64];
    msg.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    msg.push(0);
    msg.extend_from_slice(transcript_hash);
    msg
}

/// PKCS#1 v1.5 SHA-256 signature with the recorded RSA key. Signing is done
/// with the crate's bigint modular exponentiation; no external crypto library.
fn rsa_pkcs1_sha256_sign(msg: &[u8]) -> Vec<u8> {
    let spki = ferrum_crypto::spki_from_certificate(&cert_der()).unwrap();
    let n = RsaPublicKey::from_spki(&spki).unwrap().n;
    let d = Big::from_bytes_be(&hex_decode(RSA_D_HEX).unwrap());
    let digest_info = sha256_digest_info(&sha256(msg));
    let mut em = vec![0u8, 1];
    em.extend(std::iter::repeat_n(0xffu8, 256 - 3 - digest_info.len()));
    em.push(0);
    em.extend_from_slice(&digest_info);
    Big::from_bytes_be(&em).modpow(&d, &n).to_bytes_be_pad(256)
}

fn certificate_verify_body(scheme: u16, sig: &[u8]) -> Vec<u8> {
    let mut body = scheme.to_be_bytes().to_vec();
    body.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    body.extend_from_slice(sig);
    body
}

// ---------------------------------------------------------------------------
// Scripted full handshake
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Opts {
    suite: u16,
    fragment_handshake: bool,
    nst: bool,
    bad_server_finished: bool,
    alpn: Option<&'static str>,
    early_ticket: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            suite: SUITE_AES, fragment_handshake: false, nst: false,
            bad_server_finished: false, alpn: None, early_ticket: false,
        }
    }
}

fn encrypted_extensions_body(alpn: Option<&str>) -> Vec<u8> {
    let Some(protocol) = alpn else { return vec![0, 0]; };
    let mut names = vec![protocol.len() as u8];
    names.extend_from_slice(protocol.as_bytes());
    let mut list = (names.len() as u16).to_be_bytes().to_vec();
    list.extend_from_slice(&names);
    let mut exts = ext(16, &list);
    let mut body = (exts.len() as u16).to_be_bytes().to_vec();
    body.append(&mut exts);
    body
}

struct Session {
    suite: u16,
    write_app: TrafficKeys,
    read_app: TrafficKeys,
    rms: [u8; 32],
}

fn resumption_master_secret(master: &[u8], tr: &Transcript) -> [u8; 32] {
    let v = kdf::derive_secret(master, "resumption", &tr.hash());
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    out
}

fn send_hs(s: &mut TcpStream, keys: &mut TrafficKeys, kind: u8, body: &[u8], fragment: bool) {
    let msg = handshake_msg(kind, body);
    if fragment {
        // Each record carries its own TLS 1.3 inner type; HandshakeBuf joins
        // the message fragments across record boundaries.
        for part in msg.chunks(7) {
            let mut plain = part.to_vec();
            plain.push(22);
            let ct = keys.seal(&plain);
            write_record(s, 23, &ct);
        }
    } else {
        let mut plain = msg;
        plain.push(22);
        let ct = keys.seal(&plain);
        write_record(s, 23, &ct);
    }
}

fn send_app(s: &mut TcpStream, keys: &mut TrafficKeys, data: &[u8], chunk: usize) {
    for part in data.chunks(chunk) {
        let mut plain = part.to_vec();
        plain.push(23); // TLS 1.3 inner content type for application data
        let ct = keys.seal(&plain);
        write_record(s, 23, &ct);
    }
}

fn read_client_app(s: &mut TcpStream, keys: &mut TrafficKeys) -> Vec<u8> {
    let (typ, ct) = read_record(s);
    assert_eq!(typ, 23);
    let mut plain = keys.open(&ct).unwrap();
    assert_eq!(plain.pop(), Some(23));
    plain
}

fn server_handshake(s: &mut TcpStream, opts: &Opts) -> Session {
    let ch = read_client_hello(s);
    assert_recorded_client_hello(&ch);
    let client_public = client_key_share(&ch);
    let (server_public, server_private) = x25519::key_pair(&SERVER_SEED);
    let sh = server_hello(opts.suite, &server_public, client_session_id(&ch), None);
    write_record(s, 22, &handshake_msg(2, &sh));

    let shared = x25519::x25519(&server_private, &client_public);
    let mut tr = Transcript::new();
    tr.add(1, &ch);
    tr.add(2, &sh);
    let th = tr.hash();
    let early = kdf::hkdf_extract(&[0u8; 32], &[0u8; 32]);
    let derived = kdf::hkdf_expand_label(&early, "derived", &sha256(&[]), 32);
    let handshake_secret = kdf::hkdf_extract(&derived, &shared);
    let c_hs_secret = kdf::derive_secret(&handshake_secret, "c hs traffic", &th);
    let s_hs_secret = kdf::derive_secret(&handshake_secret, "s hs traffic", &th);
    let mut client_hs = TrafficKeys::new(opts.suite, &c_hs_secret);
    let mut server_hs = TrafficKeys::new(opts.suite, &s_hs_secret);
    let master = kdf::hkdf_extract(
        &kdf::hkdf_expand_label(&handshake_secret, "derived", &sha256(&[]), 32),
        &[0u8; 32],
    );

    // NewSessionTicket is ignored by the client (and absent from transcript).
    if opts.nst {
        send_hs(
            s,
            &mut server_hs,
            4,
            &new_session_ticket_body(TICKET_IDENTITY, TICKET_NONCE,
                if opts.early_ticket { Some(0xffff_ffff) } else { None }),
            opts.fragment_handshake,
        );
    }
    let ee_body = encrypted_extensions_body(opts.alpn);
    send_hs(s, &mut server_hs, 8, &ee_body, opts.fragment_handshake);
    let cert_body = certificate_body(&cert_der());
    send_hs(s, &mut server_hs, 11, &cert_body, opts.fragment_handshake);
    let sig = rsa_pkcs1_sha256_sign(&cv_signed_message(&tr.hash()));
    let cv_body = certificate_verify_body(0x0401, &sig);
    send_hs(s, &mut server_hs, 15, &cv_body, opts.fragment_handshake);
    tr.add(8, &ee_body);
    tr.add(11, &cert_body);
    tr.add(15, &cv_body);

    let mut verify = hmac_sha256(&server_hs.finished_key(), &tr.hash());
    if opts.bad_server_finished {
        verify[0] ^= 1;
    }
    send_hs(s, &mut server_hs, 20, &verify, opts.fragment_handshake);
    tr.add(20, &verify);
    if opts.bad_server_finished {
        // Client rejects here; it never sends its own Finished.
        return Session {
            suite: opts.suite,
            write_app: server_hs,
            read_app: client_hs,
            rms: resumption_master_secret(&master, &tr),
        };
    }

    let (typ, body) = read_record(s);
    assert_eq!(typ, 20, "expected middlebox compatibility CCS");
    assert_eq!(body, [1]);
    let (typ, ct) = read_record(s);
    assert_eq!(typ, 23, "expected client Finished");
    let mut plain = client_hs.open(&ct).unwrap();
    assert_eq!(plain.pop(), Some(22));
    assert_eq!(plain[0], 20, "expected Finished handshake message");
    let client_verify = &plain[4..];
    assert_eq!(client_verify, hmac_sha256(&client_hs.finished_key(), &tr.hash()));

    // Traffic secrets are derived before the client's Finished enters the transcript.
    let app_hash = tr.hash();
    let write_app = TrafficKeys::new(opts.suite, &kdf::derive_secret(&master, "s ap traffic", &app_hash));
    let read_app = TrafficKeys::new(opts.suite, &kdf::derive_secret(&master, "c ap traffic", &app_hash));
    tr.add(20, client_verify);
    Session { suite: opts.suite, write_app, read_app, rms: resumption_master_secret(&master, &tr) }
}

/// Certificate-free PSK handshake: binder from the cached ticket is checked
/// against the truncated ClientHello, then selected with extension 41.
fn resumed_handshake(
    s: &mut TcpStream,
    ticket_secret: &[u8; 32],
    early_secret: Option<&[u8; 32]>,
) -> Session {
    let ch = read_client_hello(s);
    assert_recorded_client_hello(&ch);
    if early_secret.is_some() {
        let (early, _) = client_ext_with_offset(&ch, 42);
        assert!(early.is_empty(), "ClientHello early_data extension must be empty");
    }
    let (psk, psk_start) = client_ext_with_offset(&ch, 41);
    let ids_len = u16be(&psk[..2]);
    assert!(ids_len >= 2 + TICKET_IDENTITY.len() + 4);
    assert_eq!(&psk[4..4 + TICKET_IDENTITY.len()], TICKET_IDENTITY, "PSK identity");
    let binder_vec_at = 2 + ids_len;
    let binder_vec_len = u16be(&psk[binder_vec_at..]);
    assert_eq!(binder_vec_len, 33);
    let binder_at = binder_vec_at + 2;
    assert_eq!(psk[binder_at], 32);
    let binder = &psk[binder_at + 1..binder_at + 33];
    assert_eq!(binder, ferrum_tls::psk_binder(ticket_secret, &ch[..psk_start + binder_vec_at]));

    if let Some(secret) = early_secret {
        let early = kdf::hkdf_extract(&[0u8; 32], secret);
        let c_e = kdf::derive_secret(&early, "c e traffic", &sha256(&ch));
        let mut early_keys = TrafficKeys::new(SUITE_AES, &c_e);
        let (typ, ct) = read_record(s);
        assert_eq!(typ, 23, "expected 0-RTT application record");
        let mut plain = early_keys.open(&ct).expect("0-RTT record");
        assert_eq!(plain.pop(), Some(23));
        assert_eq!(plain, b"early-payload");
    }

    let client_public = client_key_share(&ch);
    let (server_public, server_private) = x25519::key_pair(&SERVER_SEED);
    let sh = server_hello(SUITE_AES, &server_public, client_session_id(&ch), Some(0));
    write_record(s, 22, &handshake_msg(2, &sh));

    let mut tr = Transcript::new();
    tr.add(1, &ch);
    tr.add(2, &sh);
    let early = kdf::hkdf_extract(&[0u8; 32], ticket_secret);
    let derived = kdf::hkdf_expand_label(&early, "derived", &sha256(&[]), 32);
    let shared = x25519::x25519(&server_private, &client_public);
    let handshake_secret = kdf::hkdf_extract(&derived, &shared);
    let c_hs_secret = kdf::derive_secret(&handshake_secret, "c hs traffic", &tr.hash());
    let s_hs_secret = kdf::derive_secret(&handshake_secret, "s hs traffic", &tr.hash());
    let mut client_hs = TrafficKeys::new(SUITE_AES, &c_hs_secret);
    let mut server_hs = TrafficKeys::new(SUITE_AES, &s_hs_secret);
    let master = kdf::hkdf_extract(
        &kdf::hkdf_expand_label(&handshake_secret, "derived", &sha256(&[]), 32),
        &[0u8; 32],
    );

    // Resumed handshakes carry no Certificate or CertificateVerify.
    let ee_body = resumed_ee_body(early_secret.is_some());
    send_hs(s, &mut server_hs, 8, &ee_body, false);
    tr.add(8, &ee_body);
    let verify = hmac_sha256(&server_hs.finished_key(), &tr.hash());
    send_hs(s, &mut server_hs, 20, &verify, false);
    tr.add(20, &verify);

    let (typ, body) = read_record(s);
    assert_eq!(typ, 20, "expected middlebox compatibility CCS");
    assert_eq!(body, [1]);
    let (typ, ct) = read_record(s);
    assert_eq!(typ, 23, "expected client Finished");
    let mut plain = client_hs.open(&ct).unwrap();
    assert_eq!(plain.pop(), Some(22));
    assert_eq!(plain[0], 20);
    assert_eq!(&plain[4..], hmac_sha256(&client_hs.finished_key(), &tr.hash()));

    let app_hash = tr.hash();
    let write_app = TrafficKeys::new(SUITE_AES, &kdf::derive_secret(&master, "s ap traffic", &app_hash));
    let read_app = TrafficKeys::new(SUITE_AES, &kdf::derive_secret(&master, "c ap traffic", &app_hash));
    tr.add(20, &plain[4..]);
    Session { suite: SUITE_AES, write_app, read_app, rms: resumption_master_secret(&master, &tr) }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn recorded_handshake_vector_aes128_gcm() {
    let (port, handle) = spawn_server(move |mut s| {
        let mut session = server_handshake(&mut s, &Opts::default());
        assert_eq!(session.suite, SUITE_AES);
        assert_eq!(read_client_app(&mut s, &mut session.read_app), b"ping-aes");
        send_app(&mut s, &mut session.write_app, b"aes-ok", 64);
    });
    let mut tls = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    tls.write_all(b"ping-aes").unwrap();
    tls.flush().unwrap();
    let mut buf = [0u8; 32];
    let n = tls.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"aes-ok");
    handle.join().unwrap();
}

#[test]
fn recorded_handshake_vector_chacha20_poly1305() {
    let (port, handle) = spawn_server(move |mut s| {
        let mut session = server_handshake(&mut s, &Opts { suite: SUITE_CHACHA, ..Opts::default() });
        assert_eq!(session.suite, SUITE_CHACHA);
        assert_eq!(read_client_app(&mut s, &mut session.read_app), b"ping-chacha");
        send_app(&mut s, &mut session.write_app, b"chacha-ok", 64);
    });
    let mut tls = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    tls.write_all(b"ping-chacha").unwrap();
    tls.flush().unwrap();
    let mut buf = [0u8; 32];
    let n = tls.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"chacha-ok");
    handle.join().unwrap();
}

#[test]
fn bad_server_finished_is_rejected() {
    let (port, handle) = spawn_server(move |mut s| {
        let _ = server_handshake(&mut s, &Opts { bad_server_finished: true, ..Opts::default() });
    });
    let err = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap_err();
    assert!(matches!(&err, TlsError::Crypto(m) if m == "server Finished failed"), "got {err:?}");
    handle.join().unwrap();
}

#[test]
fn early_fatal_alert_aborts_handshake() {
    let (port, handle) = spawn_server(move |mut s| {
        let _ = read_client_hello(&mut s);
        write_record(&mut s, 21, &[2, 40]); // fatal, handshake_failure
    });
    let err = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap_err();
    assert!(
        matches!(&err, TlsError::Alert(m) if m == "alert level=2 description=40"),
        "got {err:?}"
    );
    handle.join().unwrap();
}

#[test]
fn post_handshake_alerts_plaintext_and_encrypted() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for encrypted in [false, true] {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut session = server_handshake(&mut s, &Opts::default());
            if encrypted {
                // Alert carried as an encrypted TLS 1.3 inner plaintext.
                let mut plain = vec![2u8, 50];
                plain.push(21);
                let ct = session.write_app.seal(&plain);
                write_record(&mut s, 23, &ct);
            } else {
                write_record(&mut s, 21, &[1, 0]); // warning, close_notify
            }
        }
    });

    for expected in ["alert level=1 description=0", "alert level=2 description=50"] {
        let mut tls = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
        let mut buf = [0u8; 8];
        let err = tls.read(&mut buf).unwrap_err();
        assert!(err.to_string().contains(expected), "got {err}");
    }
    handle.join().unwrap();
}

#[test]
fn fragmented_handshake_and_application_records() {
    let (port, handle) = spawn_server(move |mut s| {
        let mut session = server_handshake(&mut s, &Opts { fragment_handshake: true, ..Opts::default() });
        send_app(&mut s, &mut session.write_app, b"fragmented-application-data", 4);
        assert_eq!(read_client_app(&mut s, &mut session.read_app), b"client-fragment-ok");
    });
    let mut tls = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    let expected = b"fragmented-application-data";
    let mut out = Vec::new();
    let mut buf = [0u8; 64];
    while out.len() < expected.len() {
        let n = tls.read(&mut buf).unwrap();
        assert!(n > 0, "premature EOF from fragmented records");
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out, expected);
    tls.write_all(b"client-fragment-ok").unwrap();
    tls.flush().unwrap();
    handle.join().unwrap();
}

#[test]
fn fragmented_server_hello_is_not_reassembled() {
    let (port, handle) = spawn_server(move |mut s| {
        let ch = read_client_hello(&mut s);
        let sh = handshake_msg(2, &server_hello(
            SUITE_AES,
            &x25519::key_pair(&SERVER_SEED).0,
            client_session_id(&ch),
            None,
        ));
        // Client rejects after the first record; ignore the closed socket.
        let mut wire = Vec::new();
        for part in sh.chunks(12) {
            wire.push(22);
            wire.extend_from_slice(&[3, 3, (part.len() >> 8) as u8, part.len() as u8]);
            wire.extend_from_slice(part);
        }
        let _ = s.write_all(&wire);
    });
    let err = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap_err();
    // ServerHello is parsed from a single record; split messages are not joined.
    assert!(matches!(&err, TlsError::Parse(m) if m == "no ServerHello"), "got {err:?}");
    handle.join().unwrap();
}

#[test]
fn psk_resumption_from_recorded_new_session_ticket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        first.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let full = server_handshake(&mut first, &Opts { nst: true, ..Opts::default() });
        let mut full_read = full.read_app.clone();
        assert_eq!(read_client_app(&mut first, &mut full_read), b"first");
        drop(first);

        let (mut second, _) = listener.accept().unwrap();
        second.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let ticket_secret = ferrum_tls::resumption_psk(&full.rms, TICKET_NONCE);
        let mut resumed = resumed_handshake(&mut second, &ticket_secret, None);
        send_app(&mut second, &mut resumed.write_app, b"resumed-ok", 64);
        assert_eq!(read_client_app(&mut second, &mut resumed.read_app), b"second");
    });

    let mut first = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    assert!(!first.resumed(), "full handshake must not report resumption");
    assert_eq!(first.suite(), ferrum_tls::Suite::Aes128Gcm);
    first.write_all(b"first").unwrap();
    first.flush().unwrap();
    drop(first);

    let mut second = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    assert!(second.resumed(), "second connection must resume from PSK");
    assert!(second.did_resume());
    let mut buf = [0u8; 32];
    let n = second.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"resumed-ok");
    second.write_all(b"second").unwrap();
    second.flush().unwrap();
    handle.join().unwrap();
}

#[test]
fn alpn_h3_is_negotiated() {
    let (port, handle) = spawn_server(move |mut s| {
        let mut session = server_handshake(&mut s, &Opts { alpn: Some("h3"), ..Opts::default() });
        assert_eq!(read_client_app(&mut s, &mut session.read_app), b"h3-ping");
        send_app(&mut s, &mut session.write_app, b"h3-ok", 64);
    });
    let cfg = TlsConfig {
        alpn: vec!["h3".into(), "h2".into(), "http/1.1".into()],
        ..test_config()
    };
    let mut tls = TlsStream::connect("127.0.0.1", port, &cfg).unwrap();
    assert_eq!(tls.alpn(), Some("h3"));
    tls.write_all(b"h3-ping").unwrap();
    tls.flush().unwrap();
    let mut buf = [0u8; 16];
    let n = tls.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"h3-ok");
    handle.join().unwrap();
}

#[test]
fn key_update_rotates_both_directions() {
    let (port, handle) = spawn_server(move |mut s| {
        let mut session = server_handshake(&mut s, &Opts::default());
        let (typ, ct) = read_record(&mut s);
        assert_eq!(typ, 23, "expected encrypted KeyUpdate");
        let mut plain = session.read_app.open(&ct).expect("client KeyUpdate");
        assert_eq!(plain.pop(), Some(24));
        assert_eq!(plain, [1], "client must request an update");
        session.read_app.rotate();

        let update = vec![0u8, 24]; // request_update = 0
        let ct = session.write_app.seal(&update);
        write_record(&mut s, 23, &ct);
        session.write_app.rotate();

        send_app(&mut s, &mut session.write_app, b"updated-ok", 64);
        assert_eq!(read_client_app(&mut s, &mut session.read_app), b"client-updated");
    });
    let mut tls = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    tls.key_update(true).unwrap();
    let mut buf = [0u8; 32];
    let n = tls.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"updated-ok");
    tls.write_all(b"client-updated").unwrap();
    tls.flush().unwrap();
    handle.join().unwrap();
}

#[test]
fn zero_rtt_psk_resumption() {
    ferrum_tls::session_cache_clear();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        first.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let full = server_handshake(&mut first, &Opts { nst: true, early_ticket: true, ..Opts::default() });
        let mut read = full.read_app.clone();
        assert_eq!(read_client_app(&mut first, &mut read), b"first");
        drop(first);

        let (mut second, _) = listener.accept().unwrap();
        second.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let ticket_secret = ferrum_tls::resumption_psk(&full.rms, TICKET_NONCE);
        let mut resumed = resumed_handshake(&mut second, &ticket_secret, Some(&ticket_secret));
        send_app(&mut second, &mut resumed.write_app, b"resumed-ok", 64);
        assert_eq!(read_client_app(&mut second, &mut resumed.read_app), b"second");
    });

    let mut first = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    first.write_all(b"first").unwrap();
    first.flush().unwrap();
    drop(first);

    let cfg = TlsConfig {
        early_data: b"early-payload".to_vec(),
        ..test_config()
    };
    let mut second = TlsStream::connect("127.0.0.1", port, &cfg).unwrap();
    assert!(second.resumed(), "0-RTT connection must resume from PSK");
    assert!(second.early_data_accepted(), "server accepted 0-RTT");
    let mut buf = [0u8; 32];
    let n = second.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"resumed-ok");
    second.write_all(b"second").unwrap();
    second.flush().unwrap();
    handle.join().unwrap();
}

#[test]
fn quic_secrets_exported_from_live_handshake() {
    let (port, handle) = spawn_server(move |mut s| {
        let _ = server_handshake(&mut s, &Opts::default());
    });
    let tls = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
    let dcid = h("8394c8f03e515708");
    let secrets = tls.export_quic_secrets(&dcid).unwrap();
    assert_eq!(secrets.initial.client.as_ref().unwrap().key, h("1f369613dd76d5467730efcbe3b1a22d"));
    assert!(secrets.handshake.client.is_some() && secrets.handshake.server.is_some());
    assert!(secrets.one_rtt.client.is_some() && secrets.one_rtt.server.is_some());
    assert!(secrets.early_data.client.is_none());
    handle.join().unwrap();
}

/// Full-handshake latency budget: <80 ms in release on this workstation.
/// Ignored by default; run with `--ignored --nocapture`.
#[test]
#[ignore]
fn handshake_latency_budget() {
    let mut total = 0.0f64;
    let rounds = 20;
    for _ in 0..rounds {
        let start = Instant::now();
        let (port, handle) = spawn_server(move |mut s| {
            let _ = server_handshake(&mut s, &Opts::default());
        });
        let _ = TlsStream::connect("127.0.0.1", port, &test_config()).unwrap();
        handle.join().unwrap();
        total += start.elapsed().as_secs_f64() * 1000.0;
    }
    let avg = total / rounds as f64;
    eprintln!("full TLS handshake: {avg:.2} ms average over {rounds} rounds");
    if !cfg!(debug_assertions) {
        assert!(avg < 80.0, "TLS budget exceeded: {avg:.2} ms");
    }
}

/// Real network smoke test; ignored by default so CI stays offline.
#[test]
#[ignore]
fn live_handshake_example_com() {
    let cfg = TlsConfig::default();
    let mut tls = TlsStream::connect("example.com", 443, &cfg).unwrap();
    tls.write_all(b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n").unwrap();
    tls.flush().unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    while out.len() < 64 {
        let n = tls.read(&mut buf).unwrap();
        assert!(n > 0, "empty response");
        out.extend_from_slice(&buf[..n]);
    }
    assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1"));
    assert!(tls.alpn().is_none() || tls.alpn() == Some("http/1.1"));
}
