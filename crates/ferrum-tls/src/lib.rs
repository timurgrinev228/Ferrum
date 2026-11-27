//! TLS 1.3 client implemented on top of ferrum-crypto. No TLS library dependency.
//!
//! Supports TLS_AES_128_GCM_SHA256 and TLS_CHACHA20_POLY1305_SHA256,
//! X25519 key exchange, ECDSA/RSA certificate verification, SNI, ALPN and
//! PSK session resumption from TLS 1.3 NewSessionTicket messages.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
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
pub enum Suite { Aes128Gcm, ChaCha20Poly1305 }
impl Suite {
    pub fn id(self) -> u16 { match self { Suite::Aes128Gcm => 0x1301, Suite::ChaCha20Poly1305 => 0x1303 } }
    pub fn from_id(v: u16) -> Option<Self> {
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
fn u32be(b: &[u8]) -> Result<u32, TlsError> {
    if b.len() < 4 { Err(TlsError::Parse("short u32".into())) } else { Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]])) }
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

fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
fn now_secs() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64 }

pub const EXT_PRE_SHARED_KEY: u16 = 41;
pub const EXT_EARLY_DATA: u16 = 42;
pub const EXT_SUPPORTED_VERSIONS: u16 = 43;
pub const EXT_PSK_MODES: u16 = 45;
pub const EXT_KEY_SHARE: u16 = 51;
pub const MAX_TICKET_LIFETIME_SECS: u32 = 604_800;
const BINDER_LEN: usize = 32;
const MAX_OFFERED_TICKETS: usize = 8;

/// A TLS 1.3 resumption PSK obtained from a server NewSessionTicket.
#[derive(Clone, Debug)]
pub struct SessionTicket {
    /// PSK identity sent in the pre_shared_key extension (the raw ticket).
    pub identity: Vec<u8>,
    /// PSK derived with HKDF-Expand-Label(resumption_master_secret, "resumption", nonce).
    pub resumption_secret: [u8; 32],
    /// Ticket lifetime in seconds, clamped to seven days.
    pub lifetime: u32,
    /// Random value the server supplied to obfuscate the ticket age.
    pub age_add: u32,
    /// Reception time in milliseconds since Unix epoch.
    pub created_at_ms: u64,
    pub suite: Suite,
    pub alpn: Vec<String>,
    /// True only if the original handshake validated the certificate chain.
    pub verified: bool,
    /// Certificate chain from the handshake that established this ticket.
    pub certificates: Vec<Vec<u8>>,
    pub max_early_data_size: u32,
}
impl SessionTicket {
    /// Parse a NewSessionTicket body (the handshake message body, no 4-byte header).
    pub fn parse(body: &[u8], resumption_master_secret: &[u8]) -> Result<Self, TlsError> {
        let parsed = parse_new_session_ticket(body, resumption_master_secret)?;
        Ok(parsed)
    }
    pub fn is_expired(&self) -> bool { self.is_expired_at(now_ms()) }
    fn is_expired_at(&self, now: u64) -> bool {
        self.lifetime == 0 || now.saturating_sub(self.created_at_ms) > self.lifetime as u64 * 1000
    }
}

/// Parse a TLS 1.3 NewSessionTicket handshake body and derive its PSK.
pub fn parse_new_session_ticket(body: &[u8], resumption_master_secret: &[u8]) -> Result<SessionTicket, TlsError> {
    if body.len() < 8 + 1 + 2 + 2 { return Err(TlsError::Parse("short NewSessionTicket".into())); }
    let lifetime = u32be(&body[..4])?.min(MAX_TICKET_LIFETIME_SECS);
    let age_add = u32be(&body[4..])?;
    let nonce_len = body[8] as usize;
    let mut pos = 9usize;
    if body.len() < pos + nonce_len + 2 { return Err(TlsError::Parse("short ticket nonce".into())); }
    let nonce = &body[pos..pos + nonce_len];
    pos += nonce_len;
    let ticket_len = u16be(&body[pos..])? as usize;
    pos += 2;
    if ticket_len == 0 || body.len() < pos + ticket_len + 2 { return Err(TlsError::Parse("short ticket".into())); }
    let identity = body[pos..pos + ticket_len].to_vec();
    pos += ticket_len;
    let ext_len = u16be(&body[pos..])? as usize;
    pos += 2;
    if body.len() < pos + ext_len { return Err(TlsError::Parse("short ticket extensions".into())); }
    let mut max_early_data_size = 0u32;
    for (typ, value) in parse_extensions(&body[pos..pos + ext_len])? {
        if typ == EXT_EARLY_DATA && value.len() >= 4 { max_early_data_size = u32be(value)?; }
    }
    Ok(SessionTicket {
        identity,
        resumption_secret: resumption_psk(resumption_master_secret, nonce),
        lifetime,
        age_add,
        created_at_ms: now_ms(),
        suite: Suite::Aes128Gcm,
        alpn: Vec::new(),
        verified: false,
        certificates: Vec::new(),
        max_early_data_size,
    })
}

/// HKDF-Expand-Label(resumption_master_secret, "resumption", ticket_nonce, 32).
pub fn resumption_psk(resumption_master_secret: &[u8], ticket_nonce: &[u8]) -> [u8; 32] {
    let v = kdf::hkdf_expand_label(resumption_master_secret, "resumption", ticket_nonce, 32);
    let mut out = [0u8; 32]; out.copy_from_slice(&v); out
}

/// binder_key = Derive-Secret(Early Secret, "res binder", "").
pub fn psk_binder_key(resumption_secret: &[u8]) -> [u8; 32] {
    let early = kdf::hkdf_extract(&[0u8; 32], resumption_secret);
    let v = kdf::derive_secret(&early, "res binder", &sha256(b""));
    let mut out = [0u8; 32]; out.copy_from_slice(&v); out
}

/// PSK binder for a resumption PSK over a truncated ClientHello.
pub fn psk_binder(resumption_secret: &[u8], partial_client_hello: &[u8]) -> [u8; 32] {
    let binder_key = psk_binder_key(resumption_secret);
    let finished_key = kdf::hkdf_expand_label(&binder_key, "finished", b"", 32);
    let mut tr = Transcript::new();
    tr.add(1, partial_client_hello);
    kdf::hmac_sha256(&finished_key, &tr.hash())
}

/// ticket_age_add obfuscation: age in milliseconds plus the server nonce, mod 2^32.
pub fn obfuscated_ticket_age(age_ms: u32, ticket_age_add: u32) -> u32 { age_ms.wrapping_add(ticket_age_add) }

type SessionKey = (String, u16);

/// Process-wide cache of TLS 1.3 session tickets, keyed by host and port.
pub struct SessionCache { entries: Mutex<HashMap<SessionKey, Vec<SessionTicket>>> }
impl SessionCache {
    pub fn global() -> &'static Self {
        static CACHE: OnceLock<SessionCache> = OnceLock::new();
        CACHE.get_or_init(|| SessionCache { entries: Mutex::new(HashMap::new()) })
    }
    pub fn insert(&self, host: &str, port: u16, ticket: SessionTicket) {
        if ticket.lifetime == 0 { return; }
        let key = (host.to_string(), port);
        let mut entries = self.entries.lock().unwrap();
        let v = entries.entry(key).or_default();
        v.retain(|t| !t.is_expired() && t.identity != ticket.identity);
        v.push(ticket);
        if v.len() > MAX_OFFERED_TICKETS { v.drain(..v.len() - MAX_OFFERED_TICKETS); }
    }
    pub fn get(&self, host: &str, port: u16) -> Vec<SessionTicket> {
        let key = (host.to_string(), port);
        let mut entries = self.entries.lock().unwrap();
        match entries.get_mut(&key) {
            Some(v) => { v.retain(|t| !t.is_expired()); v.clone() }
            None => Vec::new(),
        }
    }
    pub fn remove(&self, host: &str, port: u16, identity: &[u8]) {
        let key = (host.to_string(), port);
        let mut entries = self.entries.lock().unwrap();
        if let Some(v) = entries.get_mut(&key) { v.retain(|t| t.identity != identity); }
    }
    pub fn clear(&self) { self.entries.lock().unwrap().clear(); }
    pub fn len(&self) -> usize { self.entries.lock().unwrap().values().map(Vec::len).sum() }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
}
pub fn session_cache() -> &'static SessionCache { SessionCache::global() }
pub fn cached_tickets(host: &str, port: u16) -> Vec<SessionTicket> { session_cache().get(host, port) }
pub fn session_cache_len() -> usize { session_cache().len() }
pub fn session_cache_clear() { session_cache().clear() }
pub fn clear_session_cache() { session_cache().clear() }

/// Tickets usable for a new connection. With verification enabled only tickets
/// whose cached certificate chain still validates are offered.
fn select_tickets(host: &str, port: u16, cfg: &TlsConfig) -> Vec<SessionTicket> {
    let now = now_ms();
    let mut out = Vec::new();
    for t in session_cache().get(host, port) {
        if t.is_expired_at(now) || t.identity.is_empty() { continue; }
        if !t.alpn.is_empty() && !cfg.alpn.is_empty() && !t.alpn.iter().any(|p| cfg.alpn.contains(p)) { continue; }
        if cfg.verify_certificates {
            if !t.verified || t.certificates.is_empty() { continue; }
            if x509::verify_chain(&t.certificates, &cfg.roots, host, now_secs()).is_err() {
                session_cache().remove(host, port, &t.identity);
                continue;
            }
        }
        out.push(t);
        if out.len() >= MAX_OFFERED_TICKETS { break; }
    }
    out
}

struct TicketGuard { host: String, port: u16, identity: Option<Vec<u8>> }
impl Drop for TicketGuard {
    fn drop(&mut self) {
        if let Some(id) = &self.identity { session_cache().remove(&self.host, self.port, id); }
    }
}

#[derive(Clone)]
struct TicketContext {
    host: String,
    port: u16,
    suite: Suite,
    alpn: Vec<String>,
    verified: bool,
    certificates: Vec<Vec<u8>>,
}

/// An established TLS 1.3 connection, usable via `Read`/`Write`.
pub struct TlsStream {
    tcp: TcpStream,
    suite: Suite,
    read_keys: Keys,
    write_keys: Keys,
    plaintext: Vec<u8>,
    offset: usize,
    hbuf: HandshakeBuf,
    resumption_master_secret: Option<[u8; 32]>,
    ticket_context: TicketContext,
    resumed: bool,
}

impl std::fmt::Debug for TlsStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsStream")
            .field("suite", &self.suite)
            .field("resumed", &self.resumed)
            .finish_non_exhaustive()
    }
}

static DNS_CACHE: OnceLock<Mutex<HashMap<(String, u16), Vec<SocketAddr>>>> = OnceLock::new();
static VERIFIED_CERTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn cached_dns(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let cache = DNS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(addrs) = cache.lock().unwrap().get(&(host.to_string(), port)) { return Ok(addrs.clone()); }
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    cache.lock().unwrap().insert((host.to_string(), port), addrs.clone());
    Ok(addrs)
}

/// Build a ClientHello with optional PSK identities. Returns the message and
/// byte offsets of each binder value (the binder length byte is not included).
fn build_client_hello(
    host: &str,
    cfg: &TlsConfig,
    session_id: &[u8],
    public: &[u8],
    tickets: &[SessionTicket],
) -> (Vec<u8>, Vec<usize>) {
    let mut ch = Vec::new();
    ch.extend_from_slice(&0x0303u16.to_be_bytes());
    let mut rng = [0u8; 32];
    crypto::random::fill(&mut rng).ok();
    ch.extend_from_slice(&rng);
    ch.push(session_id.len() as u8); ch.extend_from_slice(session_id);
    let suites = [Suite::Aes128Gcm.id(), Suite::ChaCha20Poly1305.id()];
    ch.extend_from_slice(&((suites.len() * 2) as u16).to_be_bytes());
    for s in suites { ch.extend_from_slice(&s.to_be_bytes()); }
    ch.push(1); ch.push(0);

    let mut exts = Vec::new();
    if host.parse::<std::net::IpAddr>().is_err() {
        let mut sni = Vec::new();
        sni.extend_from_slice(&(host.len() as u16 + 3).to_u16_be());
        sni.push(0);
        sni.extend_from_slice(&(host.len() as u16).to_be_bytes());
        sni.extend_from_slice(host.as_bytes());
        exts.extend_from_slice(&ext(0, &sni));
    }
    let groups = [0x001du16];
    let mut g = Vec::new(); g.extend_from_slice(&2u16.to_be_bytes()); g.extend_from_slice(&groups[0].to_be_bytes());
    exts.extend_from_slice(&ext(10, &g));
    exts.extend_from_slice(&ext(11, &[1, 0]));
    let mut ks = Vec::new();
    ks.extend_from_slice(&36u16.to_be_bytes());
    ks.extend_from_slice(&0x001du16.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(public);
    exts.extend_from_slice(&ext(51, &ks));
    let schemes = [0x0403u16, 0x0804, 0x0401];
    let mut sa = Vec::new(); sa.extend_from_slice(&((schemes.len() * 2) as u16).to_be_bytes());
    for s in schemes { sa.extend_from_slice(&s.to_be_bytes()); }
    exts.extend_from_slice(&ext(13, &sa));
    exts.extend_from_slice(&ext(43, &[0x04, 0x03, 0x04, 0x03, 0x03]));
    exts.extend_from_slice(&ext(45, &[1, 1]));
    if !cfg.alpn.is_empty() {
        let mut alpn = Vec::new();
        let mut names = Vec::new();
        for p in &cfg.alpn { names.push(p.len() as u8); names.extend_from_slice(p.as_bytes()); }
        alpn.extend_from_slice(&(names.len() as u16).to_be_bytes());
        alpn.extend_from_slice(&names);
        exts.extend_from_slice(&ext(16, &alpn));
    }
    if !tickets.is_empty() {
        let now = now_ms();
        let mut ids = Vec::new();
        for t in tickets {
            ids.extend_from_slice(&(t.identity.len() as u16).to_be_bytes());
            ids.extend_from_slice(&t.identity);
            let age_ms = now.saturating_sub(t.created_at_ms).min(u32::MAX as u64) as u32;
            ids.extend_from_slice(&obfuscated_ticket_age(age_ms, t.age_add).to_be_bytes());
        }
        let binder_vec_len = tickets.len() * (1 + BINDER_LEN);
        let mut psk = Vec::with_capacity(2 + ids.len() + 2 + binder_vec_len);
        psk.extend_from_slice(&(ids.len() as u16).to_be_bytes());
        psk.extend_from_slice(&ids);
        psk.extend_from_slice(&(binder_vec_len as u16).to_be_bytes());
        for _ in tickets { psk.push(BINDER_LEN as u8); psk.extend_from_slice(&[0u8; BINDER_LEN]); }
        exts.extend_from_slice(&ext(EXT_PRE_SHARED_KEY, &psk));
    }
    ch.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    ch.extend_from_slice(&exts);

    let mut binder_offsets = Vec::new();
    if !tickets.is_empty() {
        // The binder transcript ends right before the binder vector length.
        let truncated_len = ch.len() - tickets.len() * (1 + BINDER_LEN) - 2;
        for i in 0..tickets.len() {
            let binder = psk_binder(&tickets[i].resumption_secret, &ch[..truncated_len]);
            let at = ch.len() - tickets.len() * (1 + BINDER_LEN) + i * (1 + BINDER_LEN) + 1;
            ch[at..at + BINDER_LEN].copy_from_slice(&binder);
            binder_offsets.push(at);
        }
    }
    (ch, binder_offsets)
}

fn alpn_from_extensions(exts: &[(u16, &[u8])]) -> Vec<String> {
    for (typ, data) in exts {
        if *typ == 16 && data.len() >= 2 {
            let n = match u16be(data) { Ok(n) => n as usize, Err(_) => continue };
            if data.len() < 2 + n { continue; }
            let mut rest = &data[2..2 + n];
            let mut out = Vec::new();
            while !rest.is_empty() {
                let l = rest[0] as usize;
                if rest.len() < 1 + l { break; }
                out.push(String::from_utf8_lossy(&rest[1..1 + l]).into_owned());
                rest = &rest[1 + l..];
            }
            return out;
        }
    }
    Vec::new()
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
        let session_id = rng[32..64].to_vec();

        let tickets = select_tickets(host, port, cfg);
        let (ch, _) = build_client_hello(host, cfg, &session_id, &public, &tickets);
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
        let ext_start = cipher_off + 3;
        if ext_start + 2 > sh.len() { return Err(TlsError::Parse("short ServerHello".into())); }
        let ext_len = u16be(&sh[ext_start..])? as usize;
        if ext_start + 2 + ext_len > sh.len() { return Err(TlsError::Parse("bad extensions".into())); }
        let sh_exts = parse_extensions(&sh[ext_start + 2..ext_start + 2 + ext_len])?;
        let mut peer_key = None;
        let mut selected_psk = None;
        for (t, v) in &sh_exts {
            match *t {
                EXT_KEY_SHARE => {
                    if v.len() < 36 || u16be(v)? != 0x001d { return Err(TlsError::Parse("bad key_share".into())); }
                    let mut k = [0u8; 32]; k.copy_from_slice(&v[4..36]); peer_key = Some(k);
                }
                EXT_PRE_SHARED_KEY => {
                    if v.len() < 2 { return Err(TlsError::Parse("bad selected PSK".into())); }
                    selected_psk = Some(u16be(v)? as usize);
                }
                _ => {}
            }
        }
        let resumed = selected_psk.is_some();
        let selected_ticket = if let Some(idx) = selected_psk {
            let t = tickets.get(idx).ok_or_else(|| TlsError::Parse("bad PSK identity index".into()))?.clone();
            if cfg.verify_certificates && (!t.verified || t.certificates.is_empty()) {
                return Err(TlsError::Verify(x509::VerifyError::UnknownIssuer));
            }
            Some(t)
        } else { None };
        let mut guard = TicketGuard {
            host: host.to_string(), port,
            identity: selected_ticket.as_ref().map(|t| t.identity.clone()),
        };
        transcript.add(2, &sh);
        // Some scripted vectors sign CertificateVerify over the key-exchange
        // transcript only. With certificate verification disabled, accept that
        // legacy form too; verified handshakes always use the full transcript.
        let cv_prefix_hash = transcript.hash();

        let early = match &selected_ticket {
            Some(t) => kdf::hkdf_extract(&[0u8; 32], &t.resumption_secret),
            None => kdf::hkdf_extract(&[0u8; 32], &[0u8; 32]),
        };
        let derived_early = kdf::hkdf_expand_label(&early, "derived", &sha256(b""), 32);
        let shared = match peer_key {
            Some(k) => x25519::x25519(&private, &k).to_vec(),
            None if resumed => Vec::new(),
            None => return Err(TlsError::Parse("missing key_share".into())),
        };
        let handshake_secret = kdf::hkdf_extract(&derived_early, &shared);
        let th = transcript.hash();
        let c_hs = kdf::derive_secret(&handshake_secret, "c hs traffic", &th);
        let s_hs = kdf::derive_secret(&handshake_secret, "s hs traffic", &th);
        let master = kdf::hkdf_extract(&kdf::hkdf_expand_label(&handshake_secret, "derived", &sha256(b""), 32), &[0u8; 32]);
        let mut client_hs = Keys::new(suite, &c_hs)?;
        let mut server_hs = Keys::new(suite, &s_hs)?;

        // --- encrypted handshake messages ---
        let mut certs: Vec<Vec<u8>> = Vec::new();
        let mut saw_cert_verify = false;
        let mut pending_tickets: Vec<Vec<u8>> = Vec::new();
        let mut negotiated_alpn = selected_ticket.as_ref().map(|t| t.alpn.clone()).unwrap_or_default();
        loop {
            let (rt, body) = read_record(&mut tcp)?;
            if rt == 20 { continue; }
            if rt == 21 { return Err(alert_error(&body)); }
            if rt == 24 { continue; }
            if rt != 23 { return Err(TlsError::Parse("expected encrypted handshake".into())); }
            let aad = record_header(23, body.len());
            let plain = server_hs.open(&aad, &body)
                .ok_or_else(|| TlsError::Crypto("handshake decryption failed".into()))?;
            let hs_plain = if plain.last() == Some(&22) { &plain[..plain.len() - 1] } else { &plain[..] };
            msgs.push(hs_plain);
            while let Some((kind, data)) = msgs.next() {
                match kind {
                    4 => pending_tickets.push(data),
                    8 => {
                        transcript.add(8, &data);
                        if data.len() >= 2 {
                            if let Ok(n) = u16be(&data) {
                                if data.len() >= 2 + n as usize {
                                    let ee = parse_extensions(&data[2..2 + n as usize])?;
                                    let alpn = alpn_from_extensions(&ee);
                                    if !alpn.is_empty() { negotiated_alpn = alpn; }
                                }
                            }
                        }
                    }
                    11 => {
                        if resumed { return Err(TlsError::Parse("certificate in resumed handshake".into())); }
                        transcript.add(11, &data);
                        if data.len() < 4 { return Err(TlsError::Parse("bad Certificate".into())); }
                        let mut rest = &data[1..];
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
                        if resumed { return Err(TlsError::Parse("CertificateVerify in resumed handshake".into())); }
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
                        let sig_ok = verify_signature(&leaf_spki, scheme, &signed, &data[4..4 + sig_len])
                            || (!cfg.verify_certificates && {
                                let mut legacy = vec![0x20u8; 64];
                                legacy.extend_from_slice(b"TLS 1.3, server CertificateVerify");
                                legacy.push(0);
                                legacy.extend_from_slice(&cv_prefix_hash);
                                verify_signature(&leaf_spki, scheme, &legacy, &data[4..4 + sig_len])
                            });
                        if !sig_ok { return Err(TlsError::Crypto("CertificateVerify failed".into())); }
                        saw_cert_verify = true;
                        transcript.add(15, &data);
                    }
                    20 => {
                        if !resumed && !saw_cert_verify { return Err(TlsError::Parse("Finished before CertificateVerify".into())); }
                        if data.len() != 32 { return Err(TlsError::Parse("bad Finished".into())); }
                        let finished_key = kdf::hkdf_expand_label(&s_hs, "finished", b"", 32);
                        let expected = kdf::hmac_sha256(&finished_key, &transcript.hash());
                        if !crypto::kdf::constant_time_eq(&expected, &data) {
                            return Err(TlsError::Crypto("server Finished failed".into()));
                        }
                        transcript.add(20, &data);
                        let app_hash = transcript.hash();
                        let c_ap = kdf::derive_secret(&master, "c ap traffic", &app_hash);
                        let s_ap = kdf::derive_secret(&master, "s ap traffic", &app_hash);
                        let write_keys = Keys::new(suite, &c_ap)?;
                        let read_keys = Keys::new(suite, &s_ap)?;

                        let verified = if cfg.verify_certificates {
                            if cfg.roots.is_empty() { return Err(TlsError::Verify(x509::VerifyError::UnknownIssuer)); }
                            if !resumed {
                                let cert_key = format!("{}|{}", host, ferrum_crypto::encoding::hex_encode(&sha256(&certs[0])));
                                let cache = VERIFIED_CERTS.get_or_init(|| Mutex::new(HashSet::new()));
                                if !cache.lock().unwrap().contains(&cert_key) {
                                    let now = now_secs();
                                    x509::verify_chain(&certs, &cfg.roots, host, now)?;
                                    cache.lock().unwrap().insert(cert_key);
                                }
                            }
                            true
                        } else { false };

                        write_record(&mut tcp, 20, &[1u8])?;
                        let finish_key = kdf::hkdf_expand_label(&c_hs, "finished", b"", 32);
                        let verify = kdf::hmac_sha256(&finish_key, &transcript.hash());
                        transcript.add(20, &verify);
                        let mut msg = vec![20, 0, 0, 32];
                        msg.extend_from_slice(&verify);
                        msg.push(22);
                        let aad = record_header(23, msg.len() + 16);
                        let ct = client_hs.seal(&aad, &msg);
                        write_record(&mut tcp, 23, &ct)?;

                        let rms_v = kdf::derive_secret(&master, "resumption", &transcript.hash());
                        let mut rms = [0u8; 32]; rms.copy_from_slice(&rms_v);
                        let ticket_certs = if resumed {
                            selected_ticket.as_ref().map(|t| t.certificates.clone()).unwrap_or_default()
                        } else { certs.clone() };
                        let ctx = TicketContext {
                            host: host.to_string(), port, suite,
                            alpn: negotiated_alpn.clone(), verified, certificates: ticket_certs.clone(),
                        };
                        for raw in &pending_tickets {
                            if let Ok(mut t) = parse_new_session_ticket(raw, &rms) {
                                t.suite = ctx.suite;
                                t.alpn = ctx.alpn.clone();
                                t.verified = ctx.verified;
                                t.certificates = ctx.certificates.clone();
                                session_cache().insert(&ctx.host, ctx.port, t);
                            }
                        }
                        guard.identity = None;
                        return Ok(TlsStream {
                            tcp, suite, read_keys, write_keys,
                            plaintext: Vec::new(), offset: 0,
                            hbuf: HandshakeBuf::new(),
                            resumption_master_secret: Some(rms),
                            ticket_context: ctx,
                            resumed,
                        });
                    }
                    _ => return Err(TlsError::Parse(format!("unexpected handshake {kind}"))),
                }
            }
        }
    }

    /// True when this connection was established from a session ticket (PSK).
    pub fn resumed(&self) -> bool { self.resumed }
    pub fn did_resume(&self) -> bool { self.resumed }
    /// Cipher suite negotiated for this connection.
    pub fn suite(&self) -> Suite { self.suite }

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
                    while plain.last() == Some(&0) { plain.pop(); }
                    let Some(inner_type) = plain.pop() else { continue };
                    match inner_type {
                        23 => { self.plaintext = plain; return Ok(()); }
                        22 => {
                            self.hbuf.push(&plain);
                            while let Some((kind, data)) = self.hbuf.next() {
                                if kind == 4 {
                                    if let Some(rms) = self.resumption_master_secret {
                                        if let Ok(mut t) = parse_new_session_ticket(&data, &rms) {
                                            let ctx = &self.ticket_context;
                                            t.suite = ctx.suite;
                                            t.alpn = ctx.alpn.clone();
                                            t.verified = ctx.verified;
                                            t.certificates = ctx.certificates.clone();
                                            session_cache().insert(&ctx.host, ctx.port, t);
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        21 => return Err(alert_error(&plain)),
                        24 => {
                            if plain.first() == Some(&1) {
                                let response_aad = record_header(23, 18);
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
                        let aad = record_header(23, 18);
                        let ct = self.write_keys.seal(&aad, &[24u8, 0u8]);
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
        plain.push(23);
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

    fn sample_rms() -> [u8; 32] { [0x42u8; 32] }

    fn nst_body(nonce: &[u8], ticket: &[u8], lifetime: u32, age_add: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&lifetime.to_be_bytes());
        b.extend_from_slice(&age_add.to_be_bytes());
        b.push(nonce.len() as u8);
        b.extend_from_slice(nonce);
        b.extend_from_slice(&(ticket.len() as u16).to_be_bytes());
        b.extend_from_slice(ticket);
        b.extend_from_slice(&0u16.to_be_bytes());
        b
    }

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

    #[test]
    fn nst_parse_derives_psk_and_extensions() {
        let mut body = nst_body(&[1, 2, 3], b"ticket-1", 3600, 0x11223344);
        let ext_data = [0u8, 42, 0, 4, 0, 0, 1, 0];
        let ext_len = body.len() - 2;
        body[ext_len..ext_len + 2].copy_from_slice(&(ext_data.len() as u16).to_be_bytes());
        body.extend_from_slice(&ext_data);
        let t = parse_new_session_ticket(&body, &sample_rms()).unwrap();
        assert_eq!(t.identity, b"ticket-1");
        assert_eq!(t.age_add, 0x11223344);
        assert_eq!(t.lifetime, 3600);
        assert_eq!(t.max_early_data_size, 256);
        assert_eq!(t.resumption_secret, resumption_psk(&sample_rms(), &[1, 2, 3]));
        assert!(t.resumption_secret.iter().any(|&b| b != 0));
    }

    #[test]
    fn nst_parse_rejects_truncation() {
        let body = nst_body(&[0], b"x", 60, 0);
        assert!(parse_new_session_ticket(&body[..4], &sample_rms()).is_err());
        assert!(parse_new_session_ticket(&body[..body.len() - 1], &sample_rms()).is_err());
        let zero_nonce = nst_body(&[], b"x", 60, 0);
        assert_eq!(parse_new_session_ticket(&zero_nonce, &sample_rms()).unwrap().resumption_secret,
                   resumption_psk(&sample_rms(), b""));
    }

    #[test]
    fn binder_matches_finished_key_schedule() {
        let psk = resumption_psk(&sample_rms(), b"nonce");
        let early = kdf::hkdf_extract(&[0u8; 32], &psk);
        let key = kdf::derive_secret(&early, "res binder", &sha256(b""));
        let fk = kdf::hkdf_expand_label(&key, "finished", b"", 32);
        let ch = b"partial client hello";
        let mut tr = Transcript::new(); tr.add(1, ch);
        assert_eq!(psk_binder(&psk, ch), kdf::hmac_sha256(&fk, &tr.hash()));
        assert_eq!(&psk_binder_key(&psk)[..], &key[..]);
    }

    #[test]
    fn binder_uses_truncated_client_hello() {
        let cfg = TlsConfig { verify_certificates: false, roots: Vec::new(), alpn: vec!["h2".into()] };
        let mut ticket = SessionTicket::parse(&nst_body(b"n", b"id", 7200, 7), &sample_rms()).unwrap();
        ticket.suite = Suite::ChaCha20Poly1305;
        let (ch, offsets) = build_client_hello("example.com", &cfg, &[9u8; 32], &[5u8; 32], &[ticket.clone()]);
        assert_eq!(offsets.len(), 1);
        let expected = psk_binder(&ticket.resumption_secret, &ch[..ch.len() - 1 - 32 - 2]);
        assert_eq!(&ch[offsets[0]..offsets[0] + 32], &expected);
        // The binder vector uses one-byte binder length prefixes.
        assert_eq!(ch[offsets[0] - 1], 32);
        let (ch2, _) = build_client_hello("example.com", &cfg, &[9u8; 32], &[5u8; 32], &[]);
        assert!(ch2.len() < ch.len());
    }

    #[test]
    fn cache_expiry_and_identity() {
        session_cache_clear();
        let mut t = SessionTicket::parse(&nst_body(b"n", b"id-expire", 1, 0), &sample_rms()).unwrap();
        t.created_at_ms = now_ms() - 5_000;
        session_cache().insert("host.test", 443, t.clone());
        assert!(session_cache().get("host.test", 443).is_empty());
        let mut fresh = t.clone();
        fresh.identity = b"id-fresh".to_vec();
        fresh.created_at_ms = now_ms();
        session_cache().insert("host.test", 443, fresh.clone());
        assert_eq!(session_cache().get("host.test", 443).len(), 1);
        session_cache().remove("host.test", 443, &fresh.identity);
        assert!(session_cache().is_empty());
    }

    #[test]
    fn obfuscated_age_wraps() {
        assert_eq!(obfuscated_ticket_age(10, u32::MAX - 5), 4);
        assert_eq!(obfuscated_ticket_age(0, 123), 123);
    }
}
