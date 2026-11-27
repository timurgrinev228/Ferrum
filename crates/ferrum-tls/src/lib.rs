//! TLS 1.3 client implemented on top of ferrum-crypto. No TLS library dependency.
//!
//! Supports TLS_AES_128_GCM_SHA256 and TLS_CHACHA20_POLY1305_SHA256,
//! X25519 key exchange, ECDSA/RSA certificate verification, SNI and ALPN.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use ferrum_crypto as crypto;
use ferrum_crypto::{AesGcm, ChaCha20Poly1305, kdf, verify_signature, x25519, x509};
use ferrum_crypto::sha256::{Sha256, sha256};

#[derive(Debug)]
pub enum TlsError {
    Io(io::Error),
    Parse(String),
    Crypto(String),
    Alert(String),
    Verify(x509::VerifyError),
    Unsupported(String),
}
impl From<io::Error> for TlsError { fn from(e: io::Error) -> Self { TlsError::Io(e) } }
impl From<x509::VerifyError> for TlsError { fn from(e: x509::VerifyError) -> Self { TlsError::Verify(e) } }
impl std::fmt::Display for TlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "TLS: {self:?}") }
}
impl std::error::Error for TlsError {}

#[derive(Clone)]
pub struct TlsConfig {
    pub verify_certificates: bool,
    pub roots: Vec<Vec<u8>>,
    pub alpn: Vec<String>,
}
impl Default for TlsConfig {
    fn default() -> Self {
        Self { verify_certificates: true, roots: x509::load_system_roots(), alpn: vec!["http/1.1".into()] }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Suite { Aes128Gcm, ChaCha20Poly1305 }
impl Suite {
    fn id(self) -> u16 { match self { Suite::Aes128Gcm => 0x1301, Suite::ChaCha20Poly1305 => 0x1303 } }
    fn from_id(v: u16) -> Option<Self> {
        match v { 0x1301 => Some(Suite::Aes128Gcm), 0x1303 => Some(Suite::ChaCha20Poly1305), _ => None }
    }
    fn key_len(self) -> usize { match self { Suite::Aes128Gcm => 16, Suite::ChaCha20Poly1305 => 32 } }
}

#[derive(Clone)]
enum Cipher { Aes(AesGcm), ChaCha(ChaCha20Poly1305) }
impl Cipher {
    fn new(suite: Suite, key: &[u8]) -> Result<Self, TlsError> {
        Ok(match suite {
            Suite::Aes128Gcm => Cipher::Aes(AesGcm::new(key).map_err(|e| TlsError::Crypto(e.into()))?),
            Suite::ChaCha20Poly1305 => {
                if key.len() != 32 { return Err(TlsError::Crypto("bad ChaCha key".into())); }
                let mut k = [0u8; 32]; k.copy_from_slice(key);
                Cipher::ChaCha(ChaCha20Poly1305::new(&k))
            }
        })
    }
    fn seal(&self, nonce: &[u8; 12], aad: &[u8], pt: &[u8]) -> Vec<u8> {
        match self {
            Cipher::Aes(a) => { let mut tag = [0u8; 16]; let ct = a.encrypt(nonce, aad, pt, &mut tag); [ct, tag.to_vec()].concat() }
            Cipher::ChaCha(c) => { let mut tag = [0u8; 16]; let ct = c.encrypt(nonce.into(), aad, pt, &mut tag); [ct, tag.to_vec()].concat() }
        }
    }
    fn open(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
        if ct.len() < 16 { return None; }
        let (body, tag) = ct.split_at(ct.len() - 16);
        match self {
            Cipher::Aes(a) => { let mut t = [0u8; 16]; t.copy_from_slice(tag); a.decrypt(nonce, aad, body, &t) }
            Cipher::ChaCha(c) => { let mut t = [0u8; 16]; t.copy_from_slice(tag); c.decrypt(nonce.into(), aad, body, &t) }
        }
    }
}

#[derive(Clone)]
struct Keys { cipher: Cipher, iv: [u8; 12], seq: u64, secret: Vec<u8> }
impl Keys {
    fn new(suite: Suite, secret: &[u8]) -> Result<Self, TlsError> {
        let key = kdf::hkdf_expand_label(secret, "key", b"", suite.key_len());
        let iv_raw = kdf::hkdf_expand_label(secret, "iv", b"", 12);
        let mut iv = [0u8; 12]; iv.copy_from_slice(&iv_raw);
        Ok(Self { cipher: Cipher::new(suite, &key)?, iv, seq: 0, secret: secret.to_vec() })
    }
    fn nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        for i in 0..8 { n[4 + i] ^= (self.seq >> (56 - 8 * i)) as u8; }
        n
    }
    fn seal(&mut self, aad: &[u8], pt: &[u8]) -> Vec<u8> {
        let out = self.cipher.seal(&self.nonce(), aad, pt);
        self.seq += 1;
        out
    }
    fn open(&mut self, aad: &[u8], ct: &[u8]) -> Option<Vec<u8>> {
        let out = self.cipher.open(&self.nonce(), aad, ct);
        if out.is_some() { self.seq += 1; }
        out
    }
}

#[derive(Clone)]
struct Transcript(Sha256);
impl Transcript {
    fn new() -> Self { Self(Sha256::new()) }
    fn add(&mut self, kind: u8, body: &[u8]) {
        let n = body.len();
        self.0.update(&[kind, (n >> 16) as u8, (n >> 8) as u8, n as u8]);
        self.0.update(body);
    }
    fn hash(&self) -> [u8; 32] { self.0.clone().finish() }
}

fn u16be(b: &[u8]) -> Result<u16, TlsError> {
    if b.len() < 2 { Err(TlsError::Parse("short u16".into())) } else { Ok(u16::from_be_bytes([b[0], b[1]])) }
}
fn ext(typ: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
    out
}
fn u24(v: usize) -> [u8; 3] { [(v >> 16) as u8, (v >> 8) as u8, v as u8] }

fn parse_extensions(data: &[u8]) -> Result<Vec<(u16, &[u8])>, TlsError> {
    let mut out = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let typ = u16be(rest)?;
        let len = u16be(&rest[2..])? as usize;
        if rest.len() < 4 + len { return Err(TlsError::Parse("short extension".into())); }
        out.push((typ, &rest[4..4 + len]));
        rest = &rest[4 + len..];
    }
    Ok(out)
}

/// An established TLS 1.3 connection, usable via `Read`/`Write`.
pub struct TlsStream {
    tcp: TcpStream,
    suite: Suite,
    read_keys: Keys,
    write_keys: Keys,
    plaintext: Vec<u8>,
    offset: usize,
}

static DNS_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(String, u16), Vec<SocketAddr>>>> = std::sync::OnceLock::new();
static VERIFIED_CERTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();

fn cached_dns(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let cache = DNS_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(addrs) = cache.lock().unwrap().get(&(host.to_string(), port)) { return Ok(addrs.clone()); }
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    cache.lock().unwrap().insert((host.to_string(), port), addrs.clone());
    Ok(addrs)
}

impl TlsStream {
    pub fn connect(host: &str, port: u16, cfg: &TlsConfig) -> Result<Self, TlsError> {
        let addrs = cached_dns(host, port).map_err(TlsError::Io)?;
        let mut connected = None;
        let mut last_err = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                Ok(s) => { connected = Some(s); break; }
                Err(e) => last_err = Some(e),
            }
        }
        let mut tcp = connected.ok_or_else(|| last_err.map(TlsError::Io).unwrap_or_else(|| TlsError::Parse("no address".into())))?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut rng = [0u8; 64];
        crypto::random::fill(&mut rng)?;
        let private: [u8; 32] = rng[..32].try_into().unwrap();
        let (public, _) = x25519::key_pair(&private);

        let mut ch = Vec::new();
        ch.extend_from_slice(&0x0303u16.to_be_bytes()); // legacy_version
        ch.extend_from_slice(&rng[32..64]); // random
        ch.push(32); ch.extend_from_slice(&rng[..32]); // legacy_session_id
        let suites = [Suite::Aes128Gcm.id(), Suite::ChaCha20Poly1305.id()];
        ch.extend_from_slice(&((suites.len() * 2) as u16).to_be_bytes());
        for s in suites { ch.extend_from_slice(&s.to_be_bytes()); }
        ch.push(1); ch.push(0); // compression methods

        let mut exts = Vec::new();
        // server_name (IP literals are not valid SNI).
        if host.parse::<std::net::IpAddr>().is_err() {
            let mut sni = Vec::new();
            sni.extend_from_slice(&(host.len() as u16 + 3).to_u16_be());
            sni.push(0);
            sni.extend_from_slice(&(host.len() as u16).to_be_bytes());
            sni.extend_from_slice(host.as_bytes());
            exts.extend_from_slice(&ext(0, &sni));
        }
        // supported_groups + key_share
        let groups = [0x001du16];
        let mut g = Vec::new(); g.extend_from_slice(&2u16.to_be_bytes()); g.extend_from_slice(&groups[0].to_be_bytes());
        exts.extend_from_slice(&ext(10, &g));
        exts.extend_from_slice(&ext(11, &[1, 0])); // point formats
        let mut ks = Vec::new();
        ks.extend_from_slice(&36u16.to_be_bytes()); // total ClientShares length
        ks.extend_from_slice(&0x001du16.to_be_bytes());
        ks.extend_from_slice(&32u16.to_be_bytes());
        ks.extend_from_slice(&public);
        exts.extend_from_slice(&ext(51, &ks));
        // signature_algorithms
        let schemes = [0x0403u16, 0x0804, 0x0401];
        let mut sa = Vec::new(); sa.extend_from_slice(&((schemes.len() * 2) as u16).to_be_bytes());
        for s in schemes { sa.extend_from_slice(&s.to_be_bytes()); }
        exts.extend_from_slice(&ext(13, &sa));
        // supported_versions
        exts.extend_from_slice(&ext(43, &[0x04, 0x03, 0x04, 0x03, 0x03]));
        exts.extend_from_slice(&ext(45, &[1, 1])); // PSK modes
        if !cfg.alpn.is_empty() {
            let mut alpn = Vec::new();
            let mut names = Vec::new();
            for p in &cfg.alpn { names.push(p.len() as u8); names.extend_from_slice(p.as_bytes()); }
            alpn.extend_from_slice(&(names.len() as u16).to_be_bytes());
            alpn.extend_from_slice(&names);
            exts.extend_from_slice(&ext(16, &alpn));
        }
        ch.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        ch.extend_from_slice(&exts);
        let mut transcript = Transcript::new();
        transcript.add(1, &ch);
        write_handshake(&mut tcp, 1, &ch)?;

        // --- ServerHello (plaintext) ---
        let (typ, body) = read_record(&mut tcp)?;
        if typ == 21 { return Err(alert_error(&body)); }
        if typ != 22 { return Err(TlsError::Parse("expected ServerHello".into())); }
        let mut msgs = HandshakeBuf::new();
        msgs.push(&body);
        let (kind, sh) = msgs.next().ok_or_else(|| TlsError::Parse("no ServerHello".into()))?;
        if kind != 2 { return Err(TlsError::Parse("not ServerHello".into())); }
        if sh.len() < 35 { return Err(TlsError::Parse("short ServerHello".into())); }
        if &sh[..2] != &[0x03, 0x03] { return Err(TlsError::Parse("bad legacy version".into())); }
        let sid_len = sh[34] as usize;
        let cipher_off = 35 + sid_len;
        if cipher_off + 3 > sh.len() { return Err(TlsError::Parse("bad session id".into())); }
        let suite = Suite::from_id(u16be(&sh[cipher_off..])?).ok_or_else(|| TlsError::Unsupported("cipher suite".into()))?;
        let ext_start = cipher_off + 3; // cipher suite + compression method
        if ext_start + 2 > sh.len() { return Err(TlsError::Parse("short ServerHello".into())); }
        let ext_len = u16be(&sh[ext_start..])? as usize;
        if ext_start + 2 + ext_len > sh.len() { return Err(TlsError::Parse("bad extensions".into())); }
        let sh_exts = parse_extensions(&sh[ext_start + 2..ext_start + 2 + ext_len])?;
        let mut peer_key = None;
        for (t, v) in sh_exts {
            if t == 51 {
                if v.len() < 36 || u16be(v)? != 0x001d { return Err(TlsError::Parse("bad key_share".into())); }
                let mut k = [0u8; 32]; k.copy_from_slice(&v[4..36]); peer_key = Some(k);
            }
        }
        let peer_key = peer_key.ok_or_else(|| TlsError::Parse("missing key_share".into()))?;
        transcript.add(2, &sh);

        let shared = x25519::x25519(&private, &peer_key);
        let th = transcript.hash();
        let early = kdf::hkdf_extract(&[0u8; 32], &[0u8; 32]);
        let handshake_secret = kdf::hkdf_extract(
            &kdf::hkdf_expand_label(&early, "derived", &sha256(b""), 32), &shared);
        let c_hs = kdf::derive_secret(&handshake_secret, "c hs traffic", &th);
        let s_hs = kdf::derive_secret(&handshake_secret, "s hs traffic", &th);
        // The second "derived" is taken from the handshake secret, not the early secret.
        let master = kdf::hkdf_extract(&kdf::hkdf_expand_label(&handshake_secret, "derived", &sha256(b""), 32), &[0u8; 32]);
        let mut client_hs = Keys::new(suite, &c_hs)?;
        let mut server_hs = Keys::new(suite, &s_hs)?;

        // --- encrypted handshake messages ---
        let mut certs: Vec<Vec<u8>> = Vec::new();
        let mut saw_cert_verify = false;
        loop {
            let (rt, body) = read_record(&mut tcp)?;
            if rt == 20 { continue; }
            if rt == 21 { return Err(alert_error(&body)); }
            if rt == 24 { // KeyUpdate in handshake keys (rare)
                continue;
            }
            if rt != 23 { return Err(TlsError::Parse("expected encrypted handshake".into())); }
            let aad = record_header(23, body.len());
            let plain = server_hs.open(&aad, &body)
                .ok_or_else(|| TlsError::Crypto("handshake decryption failed".into()))?;
            // TLS 1.3 inner plaintext ends with the real content type.
            let hs_plain = if plain.last() == Some(&22) { &plain[..plain.len() - 1] } else { &plain[..] };
            msgs.push(hs_plain);
            while let Some((kind, data)) = msgs.next() {
                match kind {
                    4 => {} // NewSessionTicket
                    8 => transcript.add(8, &data), // EncryptedExtensions
                    11 => {
                        // Certificate
                        transcript.add(11, &data);
                        if data.len() < 4 { return Err(TlsError::Parse("bad Certificate".into())); }
                        let mut rest = &data[1..]; // skip certificate_request_context
                        let total = ((rest[0] as usize) << 16) | ((rest[1] as usize) << 8) | rest[2] as usize;
                        rest = &rest[3..];
                        let end = total.min(rest.len());
                        let mut p = &rest[..end];
                        while p.len() >= 3 {
                            let n = ((p[0] as usize) << 16) | ((p[1] as usize) << 8) | p[2] as usize;
                            if p.len() < 3 + n + 2 { break; }
                            certs.push(p[3..3 + n].to_vec());
                            let ext_len = u16be(&p[3 + n..])? as usize;
                            p = &p[3 + n + 2 + ext_len.min(p.len() - 3 - n - 2)..];
                        }
                    }
                    15 => {
                        // CertificateVerify: signature scheme (2), signature (u16)
                        // RSA-PSS signatures are raw bytes, not DER, so no 0x30 marker.
                        if certs.is_empty() { return Err(TlsError::Parse("CertificateVerify before Certificate".into())); }
                        if data.len() < 4 { return Err(TlsError::Parse("bad CertificateVerify".into())); }
                        let scheme = u16be(&data[..2])?;
                        let sig_len = u16be(&data[2..])? as usize;
                        let mut signed = vec![0x20u8; 64];
                        signed.extend_from_slice(b"TLS 1.3, server CertificateVerify");
                        signed.push(0);
                        signed.extend_from_slice(&transcript.hash());
                        let leaf_spki = ferrum_crypto::spki_from_certificate(&certs[0])
                            .ok_or_else(|| TlsError::Parse("bad leaf SPKI".into()))?;
                        if !verify_signature(&leaf_spki, scheme, &signed, &data[4..4 + sig_len]) {
                            return Err(TlsError::Crypto("CertificateVerify failed".into()));
                        }
                        saw_cert_verify = true;
                        transcript.add(15, &data);
                    }
                    20 => {
                        // Finished
                        if !saw_cert_verify { return Err(TlsError::Parse("Finished before CertificateVerify".into())); }
                        if data.len() != 32 { return Err(TlsError::Parse("bad Finished".into())); }
                        let finished_key = kdf::hkdf_expand_label(&s_hs, "finished", b"", 32);
                        let expected = kdf::hmac_sha256(&finished_key, &transcript.hash());
                        if !crypto::kdf::constant_time_eq(&expected, &data) {
                            return Err(TlsError::Crypto("server Finished failed".into()));
                        }
                        transcript.add(20, &data);
                        // Derive application traffic secrets (through server Finished).
                        let app_hash = transcript.hash();
                        let c_ap = kdf::derive_secret(&master, "c ap traffic", &app_hash);
                        let s_ap = kdf::derive_secret(&master, "s ap traffic", &app_hash);
                        let write_keys = Keys::new(suite, &c_ap)?;
                        let read_keys = Keys::new(suite, &s_ap)?;

                        if cfg.verify_certificates {
                            if cfg.roots.is_empty() { return Err(TlsError::Verify(x509::VerifyError::UnknownIssuer)); }
                            let cert_key = format!("{}|{}", host, ferrum_crypto::encoding::hex_encode(&sha256(&certs[0])));
                            let cache = VERIFIED_CERTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
                            if !cache.lock().unwrap().contains(&cert_key) {
                                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
                                x509::verify_chain(&certs, &cfg.roots, host, now)?;
                                cache.lock().unwrap().insert(cert_key);
                            }
                        }

                        // Middlebox compatibility: a dummy ChangeCipherSpec.
                        write_record(&mut tcp, 20, &[1u8])?;
                        // Send our Finished, still under handshake keys.
                        let finish_key = kdf::hkdf_expand_label(&c_hs, "finished", b"", 32);
                        let verify = kdf::hmac_sha256(&finish_key, &transcript.hash());
                        transcript.add(20, &verify);
                        let mut msg = vec![20, 0, 0, 32];
                        msg.extend_from_slice(&verify);
                        msg.push(22); // TLS 1.3 inner content type: handshake
                        let aad = record_header(23, msg.len() + 16);
                        let ct = client_hs.seal(&aad, &msg);
                        write_record(&mut tcp, 23, &ct)?;

                        return Ok(TlsStream { tcp, suite, read_keys, write_keys, plaintext: Vec::new(), offset: 0 });
                    }
                    _ => return Err(TlsError::Parse(format!("unexpected handshake {kind}"))),
                }
            }
        }
    }

    fn fill(&mut self) -> Result<(), TlsError> {
        self.plaintext.clear();
        self.offset = 0;
        loop {
            let (typ, body) = read_record(&mut self.tcp)?;
            match typ {
                21 => return Err(alert_error(&body)),
                23 => {
            let aad = record_header(23, body.len());
                    let mut plain = self.read_keys.open(&aad, &body)
                        .ok_or_else(|| TlsError::Crypto("record decryption failed".into()))?;
                    // TLS 1.3 inner plaintext ends with the real content type,
                    // preceded by optional zero padding.
                    while plain.last() == Some(&0) { plain.pop(); }
                    let Some(inner_type) = plain.pop() else { continue };
                    match inner_type {
                        23 => { self.plaintext = plain; return Ok(()); }
                        22 => continue, // NewSessionTicket / post-handshake handshake
                        21 => return Err(alert_error(&plain)),
                        24 => {
                            if plain.first() == Some(&1) {
                                let response_aad = record_header(23, 17);
                                let ct = self.write_keys.seal(&response_aad, &[24u8, 0u8]);
                                write_record(&mut self.tcp, 23, &ct)?;
                            }
                            let new_secret = kdf::hkdf_expand_label(&self.read_keys.secret, "traffic upd", b"", 32);
                            self.read_keys = Keys::new(self.suite, &new_secret)?;
                            continue;
                        }
                        _ => continue,
                    }
                }
                24 => {
                    if body.first() == Some(&1) {
                        let aad = record_header(23, 1 + 16);
                        let ct = self.write_keys.seal(&aad, &[0u8]);
                        write_record(&mut self.tcp, 23, &ct)?;
                    }
                    let new_secret = kdf::hkdf_expand_label(&self.read_keys.secret, "traffic upd", b"", 32);
                    self.read_keys = Keys::new(self.suite, &new_secret)?;
                    continue;
                }
                20 => continue,
                _ => return Err(TlsError::Parse(format!("unexpected record {typ}"))),
            }
        }
    }
}

fn alert_error(body: &[u8]) -> TlsError {
    let desc = body.get(1).copied().unwrap_or(0);
    TlsError::Alert(format!("alert level={} description={}", body.first().copied().unwrap_or(0), desc))
}
fn record_header(typ: u8, len: usize) -> [u8; 5] {
    [typ, 0x03, 0x03, (len >> 8) as u8, len as u8]
}
fn read_record(tcp: &mut TcpStream) -> Result<(u8, Vec<u8>), TlsError> {
    let mut h = [0u8; 5];
    tcp.read_exact(&mut h)?;
    if h[1] != 3 { return Err(TlsError::Parse("bad record version".into())); }
    let len = u16::from_be_bytes([h[3], h[4]]) as usize;
    if len > 16384 + 256 { return Err(TlsError::Parse("record too large".into())); }
    let mut body = vec![0u8; len];
    tcp.read_exact(&mut body)?;
    Ok((h[0], body))
}
fn write_record(tcp: &mut TcpStream, typ: u8, body: &[u8]) -> Result<(), TlsError> {
    tcp.write_all(&record_header(typ, body.len()))?;
    tcp.write_all(body)?;
    Ok(())
}
fn write_handshake(tcp: &mut TcpStream, kind: u8, body: &[u8]) -> Result<(), TlsError> {
    let mut msg = vec![kind, u24(body.len())[0], u24(body.len())[1], u24(body.len())[2]];
    msg.extend_from_slice(body);
    write_record(tcp, 22, &msg)
}

struct HandshakeBuf { buf: Vec<u8>, pos: usize }
impl HandshakeBuf {
    fn new() -> Self { Self { buf: Vec::new(), pos: 0 } }
    fn push(&mut self, data: &[u8]) { self.buf.extend_from_slice(data); }
    fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        if self.buf.len() < self.pos + 4 { return None; }
        let kind = self.buf[self.pos];
        let n = ((self.buf[self.pos + 1] as usize) << 16) | ((self.buf[self.pos + 2] as usize) << 8) | self.buf[self.pos + 3] as usize;
        if self.buf.len() < self.pos + 4 + n { return None; }
        let body = self.buf[self.pos + 4..self.pos + 4 + n].to_vec();
        self.pos += 4 + n;
        Some((kind, body))
    }
}

trait U16Be { fn to_u16_be(self) -> [u8; 2]; }
impl U16Be for u16 { fn to_u16_be(self) -> [u8; 2] { self.to_be_bytes() } }

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.offset >= self.plaintext.len() { self.fill().map_err(io::Error::other)?; }
        let n = buf.len().min(self.plaintext.len() - self.offset);
        buf[..n].copy_from_slice(&self.plaintext[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
}
impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut plain = Vec::with_capacity(buf.len() + 1);
        plain.extend_from_slice(buf);
        plain.push(23); // TLS 1.3 inner content type: application_data
        let aad = record_header(23, plain.len() + 16);
        let ct = self.write_keys.seal(&aad, &plain);
        write_record(&mut self.tcp, 23, &ct).map_err(io::Error::other)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> { self.tcp.flush() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn record_and_ext_helpers() {
        assert_eq!(record_header(23, 17), [23, 3, 3, 0, 17]);
        assert_eq!(ext(43, &[1, 2]), [0, 43, 0, 2, 1, 2]);
        let suites = [Suite::Aes128Gcm, Suite::ChaCha20Poly1305];
        assert!(suites.iter().all(|s| Suite::from_id(s.id()) == Some(*s)));
    }
    #[test]
    fn cipher_roundtrip() {
        for suite in [Suite::Aes128Gcm, Suite::ChaCha20Poly1305] {
            let mut k = Keys::new(suite, &[7u8; 32]).unwrap();
            let aad = record_header(23, 3 + 16);
            let ct = k.seal(&aad, b"abc");
            k.seq -= 1;
            assert_eq!(k.open(&aad, &ct).unwrap(), b"abc");
        }
    }
}
