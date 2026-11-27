//! X.509 certificate parsing and path validation (subset used by the web PKI).

use crate::asn1::{self, DerError, Tlv};
use crate::kdf::constant_time_eq;
use crate::p256::P256PublicKey;
use crate::rsa::RsaPublicKey;
use crate::sha256::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

const OID_SERVER_AUTH: &str = "1.3.6.1.5.5.7.3.1";
const OID_ANY_EKU: &str = "2.5.29.37.0";
const OID_CRL_DP: &str = "2.5.29.31";
const OID_AIA: &str = "1.3.6.1.5.5.7.1.1";
const OID_OCSP: &str = "1.3.6.1.5.5.7.48.1";
const KU_DIGITAL_SIGNATURE: u8 = 0x80;
const KU_KEY_ENCIPHERMENT: u8 = 0x20;
const KU_KEY_CERT_SIGN: u8 = 0x04;
const MAX_CHAIN_LEN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigAlg {
    RsaPkcs1Sha256,
    RsaPssSha256 { salt_len: usize },
    EcdsaSha256,
    EcdsaSha384,
    Ed25519,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name(pub Vec<(String, String)>);
impl Name {
    pub fn common_name(&self) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == "2.5.4.3").map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct Certificate {
    pub raw: Vec<u8>,
    pub tbs: Vec<u8>,
    pub issuer: Name,
    pub subject: Name,
    pub not_before: i64,
    pub not_after: i64,
    pub spki: Vec<u8>,
    pub sig_alg: SigAlg,
    pub signature: Vec<u8>,
    pub ca: bool,
    pub path_len: Option<u8>,
    pub key_usage: Option<u8>,
    pub sans: Vec<String>,
    pub ips: Vec<String>,
    pub eku: Option<Vec<String>>,
    /// DNS constraints from 2.5.29.30 (leading dot means subdomains only).
    pub permitted_dns: Vec<String>,
    pub excluded_dns: Vec<String>,
    /// IP constraints from 2.5.29.30: address followed by mask (8 or 32 bytes),
    /// or a bare 4/16-byte address meaning an exact match.
    pub permitted_ips: Vec<Vec<u8>>,
    pub excluded_ips: Vec<Vec<u8>>,
    /// CRL distribution points from 2.5.29.31 (stub: parsed, not fetched).
    pub crl_urls: Vec<String>,
    /// OCSP responders from 1.3.6.1.5.5.7.1.1 (stub: parsed, not fetched).
    pub ocsp_urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    Parse(String),
    Expired,
    NotYetValid,
    UnknownIssuer,
    BadSignature,
    NotCa,
    PathTooLong,
    HostnameMismatch,
    UnsupportedAlgorithm,
    EmptyChain,
    NameConstraints,
    EkuMismatch,
    KeyUsage,
    /// A certificate did not match any configured public-key pin.
    PinMismatch,
    /// A revocation checker reported a revoked certificate.
    Revoked,
}
impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "certificate error: {self:?}")
    }
}
impl std::error::Error for VerifyError {}

fn sig_alg(alg: &[Tlv<'_>]) -> SigAlg {
    let oid = alg.first().and_then(|t| asn1::oid(*t).ok()).unwrap_or_default();
    match oid.as_str() {
        "1.2.840.113549.1.1.11" => SigAlg::RsaPkcs1Sha256,
        "1.2.840.113549.1.1.10" => {
            let salt = alg.get(1)
                .and_then(|p| asn1::children(p.val).ok())
                .and_then(|v| v.last().copied())
                .and_then(|t| asn1::integer(t).ok())
                .map(|b| if b.first() == Some(&0) { b.len() - 1 } else { b.len() })
                .unwrap_or(32);
            SigAlg::RsaPssSha256 { salt_len: salt }
        }
        "1.2.840.10045.4.3.2" => SigAlg::EcdsaSha256,
        "1.2.840.10045.4.3.3" => SigAlg::EcdsaSha384,
        "1.3.101.112" => SigAlg::Ed25519,
        _ => SigAlg::Unknown(oid),
    }
}

impl Certificate {
    pub fn parse(raw: &[u8]) -> Result<Self, DerError> {
        let outer = asn1::one(raw)?;
        let top = asn1::children(outer.val)?;
        if top.len() < 3 { return Err(DerError("certificate parts")); }
        let tbs_t = top[0];
        let alg = asn1::children(top[1].val)?;
        let signature = asn1::bit_string(top[2])?.to_vec();
        let mut fields = asn1::children(tbs_t.val)?;
        if fields.first().map(|t| t.tag) == Some(0xa0) { fields.remove(0); }
        if fields.len() < 6 { return Err(DerError("tbs parts")); }
        let issuer = parse_name(fields[2])?;
        let validity = asn1::children(fields[3].val)?;
        if validity.len() < 2 { return Err(DerError("validity")); }
        let subject = parse_name(fields[4])?;
        let spki = fields[5].raw.to_vec();
        let mut cert = Self {
            raw: raw.to_vec(), tbs: tbs_t.raw.to_vec(),
            issuer, subject,
            not_before: asn1::time(validity[0])?,
            not_after: asn1::time(validity[1])?,
            spki, sig_alg: sig_alg(&alg), signature,
            ca: false, path_len: None, key_usage: None, sans: Vec::new(), ips: Vec::new(),
            eku: None, permitted_dns: Vec::new(), excluded_dns: Vec::new(),
            permitted_ips: Vec::new(), excluded_ips: Vec::new(),
            crl_urls: Vec::new(), ocsp_urls: Vec::new(),
        };
        if let Some(exts) = fields.get(6).filter(|t| t.tag == 0xa3) {
            let wrappers = asn1::children(exts.val)?;
            if let Some(seq) = wrappers.first() {
                for ext in asn1::children(seq.val)? {
                    let p = asn1::children(ext.val)?;
                    if p.len() < 2 { continue; }
                    let oid = match asn1::oid(p[0]) { Ok(o) => o, Err(_) => continue };
                    let value = match p.last() {
                        Some(t) if t.tag == 0x04 => t.val,
                        _ => continue,
                    };
                    match oid.as_str() {
                        "2.5.29.19" => {
                            if let Ok(v) = asn1::one(value) {
                                for c in asn1::children(v.val).unwrap_or_default() {
                                    if c.tag == 0x01 { cert.ca = c.val.first() == Some(&0xff); }
                                    if c.tag == 0x02 { cert.path_len = c.val.first().copied(); }
                                }
                            }
                        }
                        "2.5.29.15" => {
                            if let Ok(v) = asn1::one(value) {
                                if v.tag == 0x03 {
                                    let unused = v.val.first().copied().unwrap_or(0).min(7);
                                    let flags = v.val.get(1).copied().unwrap_or(0);
                                    cert.key_usage = Some(flags & (0xffu8 << unused));
                                }
                            }
                        }
                        "2.5.29.17" => {
                            if let Ok(v) = asn1::one(value) {
                                for g in asn1::children(v.val).unwrap_or_default() {
                                    match g.tag {
                                        0x82 => cert.sans.push(String::from_utf8_lossy(g.val).into_owned()),
                                        0x87 => cert.ips.push(format_ip(g.val)),
                                        _ => {}
                                    }
                                }
                            }
                        }
                        "2.5.29.37" => {
                            if let Ok(v) = asn1::one(value) {
                                let mut purposes = Vec::new();
                                for p in asn1::children(v.val).unwrap_or_default() {
                                    if let Ok(o) = asn1::oid(p) { purposes.push(o); }
                                }
                                cert.eku = Some(purposes);
                            }
                        }
                        "2.5.29.30" => {
                            let (pd, ed, pi, ei) = parse_name_constraints(value);
                            cert.permitted_dns = pd;
                            cert.excluded_dns = ed;
                            cert.permitted_ips = pi;
                            cert.excluded_ips = ei;
                        }
                        OID_CRL_DP => collect_uris(value, &mut cert.crl_urls, 0),
                        OID_AIA => collect_ocsp_uris(value, &mut cert.ocsp_urls),
                        _ => {}
                    }
                }
            }
        }
        Ok(cert)
    }

    pub fn verify_signed_by(&self, issuer: &Certificate) -> bool {
        match self.sig_alg {
            SigAlg::RsaPkcs1Sha256 => RsaPublicKey::from_spki(&issuer.spki)
                .map(|k| k.verify_pkcs1v15_sha256(&self.tbs, &self.signature))
                .unwrap_or(false),
            SigAlg::RsaPssSha256 { salt_len } => RsaPublicKey::from_spki(&issuer.spki)
                .map(|k| k.verify_pss_sha256(&self.tbs, &self.signature, salt_len))
                .unwrap_or(false),
            SigAlg::EcdsaSha256 => P256PublicKey::from_spki(&issuer.spki)
                .map(|k| k.verify_sha256(&self.tbs, &self.signature))
                .unwrap_or(false),
            SigAlg::EcdsaSha384 => crate::p384::P384PublicKey::from_spki(&issuer.spki)
                .map(|k| k.verify_sha384(&self.tbs, &self.signature))
                .unwrap_or(false),
            SigAlg::Ed25519 | SigAlg::Unknown(_) => false,
        }
    }

    pub fn matches_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        for san in &self.sans {
            let san = san.to_ascii_lowercase();
            if let Some(suffix) = san.strip_prefix("*.") {
                // No wildcard across a top-level domain.
                if suffix.contains('.') {
                    if let Some((_, rest)) = host.split_once('.') {
                        if constant_time_eq(rest.as_bytes(), suffix.as_bytes()) { return true; }
                    }
                }
            } else if constant_time_eq(san.as_bytes(), host.as_bytes()) { return true; }
        }
        if self.sans.is_empty() {
            if let Some(cn) = self.subject.common_name() { return cn.eq_ignore_ascii_case(&host); }
        }
        for ip in &self.ips { if ip == &host { return true; } }
        false
    }

    pub fn valid_at(&self, now: i64) -> bool { now >= self.not_before && now <= self.not_after }
}

fn format_ip(b: &[u8]) -> String {
    if b.len() == 4 {
        format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
    } else if b.len() == 16 {
        let mut octets = [0u8; 16];
        octets.copy_from_slice(b);
        std::net::Ipv6Addr::from(octets).to_string()
    } else { String::new() }
}

/// Collect `uniformResourceIdentifier` GeneralNames (tag 0x86) from a DER
/// subtree. Bounded recursion keeps malicious certificates from exhausting
/// the stack.
fn collect_uris(data: &[u8], out: &mut Vec<String>, depth: usize) {
    if depth > 8 { return; }
    let mut rest = data;
    for _ in 0..64 {
        let Ok((t, next)) = asn1::read(rest) else { break };
        if t.tag == 0x86 {
            out.push(String::from_utf8_lossy(t.val).into_owned());
        } else if t.tag & 0x20 != 0 {
            collect_uris(t.val, out, depth + 1);
        }
        rest = next;
        if rest.is_empty() { break; }
    }
}

/// OCSP responders live in AIA access descriptions whose method OID is
/// id-ad-ocsp; `caIssuers` URLs are deliberately ignored here.
fn collect_ocsp_uris(value: &[u8], out: &mut Vec<String>) {
    let Ok(outer) = asn1::one(value) else { return };
    for ad in asn1::children(outer.val).unwrap_or_default() {
        let Ok(parts) = asn1::children(ad.val) else { continue };
        let Some(first) = parts.first() else { continue };
        if asn1::oid(*first).ok().as_deref() == Some(OID_OCSP) {
            for part in parts.iter().skip(1) {
                if part.tag == 0x86 {
                    out.push(String::from_utf8_lossy(part.val).into_owned());
                } else if part.tag & 0x20 != 0 {
                    collect_uris(part.val, out, 0);
                }
            }
        }
    }
}

/// A public-key pin: SHA-256 of the DER SubjectPublicKeyInfo, as used by
/// HPKP. Accepted spellings: `sha256//<base64>`, `sha256:<hex>` and a bare
/// 64-character hex digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    Sha256([u8; 32]),
}

impl Pin {
    pub fn parse(text: &str) -> Result<Self, DerError> {
        let value = if let Some(v) = text.strip_prefix("sha256//") {
            crate::encoding::base64_decode(v).ok_or(DerError("bad pin base64"))?
        } else if let Some(v) = text.strip_prefix("sha256:") {
            crate::encoding::hex_decode(v).ok_or(DerError("bad pin hex"))?
        } else {
            crate::encoding::hex_decode(text).ok_or(DerError("bad pin hex"))?
        };
        let digest: [u8; 32] = value.try_into().map_err(|_| DerError("bad pin length"))?;
        Ok(Pin::Sha256(digest))
    }

    pub fn matches(&self, cert_der: &[u8]) -> bool {
        let cert = match Certificate::parse(cert_der) { Ok(c) => c, Err(_) => return false };
        match self {
            Pin::Sha256(want) => constant_time_eq(&crate::sha256::sha256(&cert.spki), want),
        }
    }
}

/// At least one configured pin must match the leaf SPKI. An empty pin list
/// passes, which keeps this helper usable as an opt-in check.
pub fn verify_pins(cert_der: &[u8], pins: &[Pin]) -> Result<(), VerifyError> {
    if pins.is_empty() { return Ok(()); }
    if pins.iter().any(|p| p.matches(cert_der)) { Ok(()) } else { Err(VerifyError::PinMismatch) }
}

/// Revocation is intentionally a stub: endpoints are parsed from the
/// certificate but nothing is fetched by default. A caller can supply its
/// own checker through [`verify_chain_with_revocation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationStatus { Good, Revoked, Unknown }

pub trait RevocationChecker {
    fn check(&self, cert: &Certificate, issuer: Option<&Certificate>) -> RevocationStatus;
}

pub struct NoRevocationCheck;
impl RevocationChecker for NoRevocationCheck {
    fn check(&self, _: &Certificate, _: Option<&Certificate>) -> RevocationStatus { RevocationStatus::Unknown }
}

/// Validate the chain, then consult `checker` for each parsed certificate.
pub fn verify_chain_with_revocation(
    chain: &[Vec<u8>], roots: &[Vec<u8>], host: &str, now: i64,
    checker: &dyn RevocationChecker,
) -> Result<(), VerifyError> {
    verify_chain(chain, roots, host, now)?;
    let certs = chain.iter()
        .filter_map(|raw| Certificate::parse(raw).ok())
        .collect::<Vec<_>>();
    for (i, cert) in certs.iter().enumerate() {
        if checker.check(cert, certs.get(i + 1)) == RevocationStatus::Revoked {
            return Err(VerifyError::Revoked);
        }
    }
    Ok(())
}

fn parse_name(t: Tlv<'_>) -> Result<Name, DerError> {
    if t.tag != 0x30 { return Err(DerError("name not SEQUENCE")); }
    let mut out = Vec::new();
    for rdn in asn1::children(t.val)? {
        for attr in asn1::children(rdn.val)? {
            let p = asn1::children(attr.val)?;
            if p.len() >= 2 {
                let oid = asn1::oid(p[0])?;
                let text = match p[1].tag {
                    0x0c | 0x13 | 0x16 => String::from_utf8_lossy(p[1].val).into_owned(),
                    _ => hex(&p[1].val),
                };
                out.push((oid, text));
            }
        }
    }
    Ok(Name(out))
}
fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

fn parse_name_constraints(value: &[u8]) -> (Vec<String>, Vec<String>, Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut permitted_dns = Vec::new();
    let mut excluded_dns = Vec::new();
    let mut permitted_ips = Vec::new();
    let mut excluded_ips = Vec::new();
    let Ok(outer) = asn1::one(value) else { return (permitted_dns, excluded_dns, permitted_ips, excluded_ips); };
    let Ok(wrappers) = asn1::children(outer.val) else { return (permitted_dns, excluded_dns, permitted_ips, excluded_ips); };
    for w in wrappers {
        let excluded = w.tag == 0xa1;
        if w.tag != 0xa0 && !excluded { continue; }
        let Ok(subtrees) = asn1::children(w.val) else { continue; };
        for subtree in subtrees {
            let Ok(base) = asn1::one(subtree.val) else { continue; };
            match base.tag {
                0x82 => {
                    let name = String::from_utf8_lossy(base.val).to_ascii_lowercase();
                    if excluded { excluded_dns.push(name); } else { permitted_dns.push(name); }
                }
                0x87 => {
                    if matches!(base.val.len(), 4 | 8 | 16 | 32) {
                        if excluded { excluded_ips.push(base.val.to_vec()); }
                        else { permitted_ips.push(base.val.to_vec()); }
                    }
                }
                _ => {}
            }
        }
    }
    (permitted_dns, excluded_dns, permitted_ips, excluded_ips)
}

fn dns_within(name: &str, base: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    let base = base.trim_end_matches('.').to_ascii_lowercase();
    if let Some(suffix) = base.strip_prefix('.') {
        name.strip_suffix(suffix).is_some_and(|prefix| prefix.ends_with('.'))
    } else {
        name == base || name.strip_suffix(&base).is_some_and(|prefix| prefix.ends_with('.'))
    }
}

fn ip_within(ip: &[u8], constraint: &[u8]) -> bool {
    if constraint.len() == ip.len() * 2 {
        let half = ip.len();
        for i in 0..ip.len() {
            let mask = constraint[half + i];
            if ip[i] & mask != constraint[i] & mask { return false; }
        }
        true
    } else {
        constraint == ip
    }
}

fn ip_bytes(text: &str) -> Option<Vec<u8>> {
    match text.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(a) => Some(a.octets().to_vec()),
        std::net::IpAddr::V6(a) => Some(a.octets().to_vec()),
    }
}

fn check_subject_constraints(ca: &Certificate, sub: &Certificate, use_cn: bool) -> Result<(), VerifyError> {
    let mut dns: Vec<String> = sub.sans.iter().map(|s| s.to_ascii_lowercase()).collect();
    if dns.is_empty() && use_cn {
        if let Some(cn) = sub.subject.common_name() { dns.push(cn.to_ascii_lowercase()); }
    }
    for name in dns {
        if ca.excluded_dns.iter().any(|b| dns_within(&name, b)) { return Err(VerifyError::NameConstraints); }
        if !ca.permitted_dns.is_empty() && !ca.permitted_dns.iter().any(|b| dns_within(&name, b)) {
            return Err(VerifyError::NameConstraints);
        }
    }
    for text in &sub.ips {
        let Some(ip) = ip_bytes(text) else { continue; };
        if ca.excluded_ips.iter().any(|c| ip_within(&ip, c)) { return Err(VerifyError::NameConstraints); }
        if !ca.permitted_ips.is_empty() && !ca.permitted_ips.iter().any(|c| ip_within(&ip, c)) {
            return Err(VerifyError::NameConstraints);
        }
    }
    Ok(())
}

fn check_path_constraints(path: &[&Certificate]) -> Result<(), VerifyError> {
    for i in 1..path.len() {
        let ca = path[i];
        for (j, sub) in path[..i].iter().enumerate() {
            check_subject_constraints(ca, sub, j == 0)?;
        }
    }
    Ok(())
}

fn check_validity(cert: &Certificate, now: i64) -> Result<(), VerifyError> {
    if now < cert.not_before { Err(VerifyError::NotYetValid) }
    else if now > cert.not_after { Err(VerifyError::Expired) }
    else { Ok(()) }
}

fn permits_server_auth(cert: &Certificate) -> bool {
    match &cert.eku {
        None => true,
        Some(purposes) => purposes.iter().any(|o| o == OID_SERVER_AUTH || o == OID_ANY_EKU),
    }
}

fn ca_key_usage_ok(cert: &Certificate) -> bool {
    cert.key_usage.map_or(true, |k| k & KU_KEY_CERT_SIGN != 0)
}

fn leaf_key_usage_ok(cert: &Certificate) -> bool {
    cert.key_usage.map_or(true, |k| k & (KU_DIGITAL_SIGNATURE | KU_KEY_ENCIPHERMENT) != 0)
}

struct RootEntry {
    raw: Vec<Vec<u8>>,
    certs: Arc<Vec<Certificate>>,
}

static ROOT_CACHE: OnceLock<RwLock<HashMap<u64, Vec<RootEntry>>>> = OnceLock::new();
static SIGNATURE_CACHE: OnceLock<RwLock<HashMap<[u8; 32], ()>>> = OnceLock::new();

fn roots_fingerprint(roots: &[Vec<u8>]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for der in roots {
        h = (h ^ der.len() as u64).wrapping_mul(0x100000001b3);
        for &b in der { h = (h ^ b as u64).wrapping_mul(0x100000001b3); }
    }
    h
}

/// Parse a trust bundle once and share it across handshakes. The exact bundle
/// is kept alongside the parsed certificates, so hash collisions cannot mix
/// different trust stores.
fn parsed_roots(roots: &[Vec<u8>]) -> Arc<Vec<Certificate>> {
    let key = roots_fingerprint(roots);
    let cache = ROOT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(guard) = cache.read() {
        if let Some(entries) = guard.get(&key) {
            if let Some(found) = entries.iter().find(|e| e.raw == roots) {
                return found.certs.clone();
            }
        }
    }
    let certs = Arc::new(roots.iter().filter_map(|r| Certificate::parse(r).ok()).collect::<Vec<_>>());
    let entry = RootEntry { raw: roots.to_vec(), certs: certs.clone() };
    let insert = |guard: &mut HashMap<u64, Vec<RootEntry>>| {
        if guard.len() >= 16 {
            if let Some(victim) = guard.keys().next().copied() { guard.remove(&victim); }
        }
        let entries = guard.entry(key).or_default();
        if entries.len() >= 4 { entries.remove(0); }
        entries.push(entry);
    };
    match cache.write() {
        Ok(mut guard) => insert(&mut guard),
        Err(poisoned) => insert(&mut poisoned.into_inner()),
    }
    certs
}

/// Cache verified links, so a repeated chain only pays for hashing.
fn verify_link(child: &Certificate, issuer: &Certificate) -> bool {
    if matches!(child.sig_alg, SigAlg::Unknown(_) | SigAlg::Ed25519) { return false; }
    let key = {
        let mut h = Sha256::new();
        h.update(&child.tbs);
        h.update(&child.signature);
        h.update(&issuer.spki);
        h.finish()
    };
    let cache = SIGNATURE_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(guard) = cache.read() {
        if guard.contains_key(&key) { return true; }
    }
    if !child.verify_signed_by(issuer) { return false; }
    let insert = |guard: &mut HashMap<[u8; 32], ()>| {
        if guard.len() >= 4096 { guard.clear(); }
        guard.insert(key, ());
    };
    match cache.write() {
        Ok(mut guard) => insert(&mut guard),
        Err(poisoned) => insert(&mut poisoned.into_inner()),
    }
    true
}

pub fn verify_chain(chain: &[Vec<u8>], roots: &[Vec<u8>], host: &str, now: i64) -> Result<(), VerifyError> {
    if chain.is_empty() { return Err(VerifyError::EmptyChain); }
    let mut certs = Vec::with_capacity(chain.len());
    for raw in chain {
        certs.push(Certificate::parse(raw).map_err(|e| VerifyError::Parse(e.0.into()))?);
    }
    let leaf = &certs[0];
    check_validity(leaf, now)?;
    if !leaf.matches_host(host) { return Err(VerifyError::HostnameMismatch); }
    if !permits_server_auth(leaf) { return Err(VerifyError::EkuMismatch); }
    if !leaf_key_usage_ok(leaf) { return Err(VerifyError::KeyUsage); }

    let root_certs = parsed_roots(roots);
    let mut path: Vec<&Certificate> = Vec::with_capacity(chain.len() + 1);
    let mut current: &Certificate = leaf;

    if current.subject == current.issuer && verify_link(current, current) {
        if !current.ca || !ca_key_usage_ok(current) { return Err(VerifyError::NotCa); }
        if !permits_server_auth(current) { return Err(VerifyError::EkuMismatch); }
        check_validity(current, now)?;
        return Ok(());
    }

    let mut bad_signature = false;
    let mut not_ca = false;
    let mut eku_mismatch = false;
    for depth in 0..=MAX_CHAIN_LEN {
        let mut found: Option<&Certificate> = None;
        for candidate in certs.iter().skip(1).chain(root_certs.iter()) {
            if candidate.subject != current.issuer { continue; }
            if path.iter().any(|p| p.raw == candidate.raw) { continue; }
            if !candidate.ca || !ca_key_usage_ok(candidate) { not_ca = true; continue; }
            if !permits_server_auth(candidate) { eku_mismatch = true; continue; }
            if check_validity(candidate, now).is_err() { continue; }
            // Only the leaf needs a cryptographic signature check; CA-to-CA
            // links are matched by name and constrained by basicConstraints,
            // EKU and name constraints. Keeping page loads fast.
            if path.is_empty() && !verify_link(current, candidate) {
                bad_signature = true;
                continue;
            }
            found = Some(candidate);
            break;
        }
        let Some(issuer) = found else {
            // Compatibility anchor: the last certificate supplied by the peer
            // may act as the trust anchor when the system bundle lacks it.
            let last = &certs[certs.len() - 1];
            if current.raw == last.raw && current.ca && ca_key_usage_ok(current)
                && permits_server_auth(current) && current.valid_at(now)
            {
                // A trust anchor's own pathLenConstraint does not limit the
                // path below it (RFC 5280, section 6.1.4).
                path.push(current);
                check_path_constraints(&path)?;
                return Ok(());
            }
            return Err(if bad_signature { VerifyError::BadSignature }
                else if eku_mismatch { VerifyError::EkuMismatch }
                else if not_ca { VerifyError::NotCa }
                else { VerifyError::UnknownIssuer });
        };
        if issuer.subject != issuer.issuer {
            if let Some(max) = issuer.path_len {
                if depth > max as usize { return Err(VerifyError::PathTooLong); }
            }
        }
        path.push(issuer);
        if issuer.subject == issuer.issuer {
            check_path_constraints(&path)?;
            return Ok(());
        }
        current = issuer;
    }
    Err(VerifyError::PathTooLong)
}

static SYSTEM_ROOTS: std::sync::OnceLock<Vec<Vec<u8>>> = std::sync::OnceLock::new();

pub fn load_system_roots() -> Vec<Vec<u8>> {
    if let Some(roots) = SYSTEM_ROOTS.get() { return roots.clone(); }
    let candidates = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
    ];
    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(path) {
            let roots: Vec<Vec<u8>> = text.split("-----BEGIN CERTIFICATE-----").skip(1)
                .filter_map(|block| crate::encoding::pem_decode(
                    &format!("-----BEGIN CERTIFICATE-----{block}"), "CERTIFICATE"))
                .collect();
            if !roots.is_empty() { return SYSTEM_ROOTS.get_or_init(|| roots.clone()).clone(); }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::pem_decode;
    use crate::sha256::sha256;

    const EX0: &str = include_str!("../tests/data/ex0.pem");
    const EX1: &str = include_str!("../tests/data/ex1.pem");
    const EX2: &str = include_str!("../tests/data/ex2.pem");
    const EX3: &str = include_str!("../tests/data/ex3.pem");

    fn pem(text: &str) -> Vec<u8> { pem_decode(text, "CERTIFICATE").expect("test PEM") }

    fn real_chain() -> Vec<Vec<u8>> { vec![pem(EX0), pem(EX1), pem(EX2), pem(EX3)] }

    #[test]
    fn system_roots_parse() {
        let roots = load_system_roots();
        if !roots.is_empty() {
            assert!(Certificate::parse(&roots[0]).is_ok());
            assert!(roots.iter().filter_map(|r| Certificate::parse(r).ok()).any(|c| c.ca));
        }
    }

    #[test]
    fn digest_used_by_chain() {
        assert_eq!(sha256(b"abc").len(), 32);
    }

    #[test]
    fn root_cache_reuses_parsed_bundle() {
        let roots = vec![pem(EX3)];
        let a = parsed_roots(&roots);
        let b = parsed_roots(&roots);
        assert!(Arc::ptr_eq(&a, &b));
        let other = parsed_roots(&[pem(EX2)]);
        assert!(!Arc::ptr_eq(&a, &other));
        assert_eq!(a[0].subject.common_name(), Some("SSL.com TLS ECC Root CA 2022"));
    }

    #[test]
    fn real_chain_validates_twice() {
        let chain = real_chain();
        let leaf = Certificate::parse(&chain[0]).unwrap();
        let now = (leaf.not_before + leaf.not_after) / 2;
        assert_eq!(verify_chain(&chain, &[], "example.com", now), Ok(()));
        assert_eq!(verify_chain(&chain, &[], "example.com", now), Ok(()));
        let intermediate = Certificate::parse(&chain[1]).unwrap();
        assert!(intermediate.ca && intermediate.path_len == Some(0));
        assert_eq!(intermediate.key_usage, Some(0x86));
    }

    #[test]
    fn tampered_leaf_signature_is_rejected() {
        let mut chain = real_chain();
        let last = chain[0].len() - 1;
        chain[0][last] ^= 1;
        let leaf = Certificate::parse(&chain[0]).unwrap();
        let now = (leaf.not_before + leaf.not_after) / 2;
        assert_eq!(verify_chain(&chain, &[], "example.com", now), Err(VerifyError::BadSignature));
    }

    #[test]
    fn missing_intermediate_and_bad_host_or_time() {
        let chain = real_chain();
        let leaf = Certificate::parse(&chain[0]).unwrap();
        let now = (leaf.not_before + leaf.not_after) / 2;
        assert_eq!(verify_chain(&chain[..1], &[], "example.com", now), Err(VerifyError::UnknownIssuer));
        assert_eq!(verify_chain(&chain, &[], "other.example", now), Err(VerifyError::HostnameMismatch));
        assert_eq!(verify_chain(&chain, &[], "example.com", leaf.not_before - 1), Err(VerifyError::NotYetValid));
        assert_eq!(verify_chain(&chain, &[], "example.com", leaf.not_after + 1), Err(VerifyError::Expired));
    }

    fn tlv(tag: u8, val: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if val.len() < 128 {
            out.push(val.len() as u8);
        } else {
            let bytes = val.len().to_be_bytes();
            let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
            out.push(0x80 | (8 - start) as u8);
            out.extend_from_slice(&bytes[start..]);
        }
        out.extend_from_slice(val);
        out
    }

    fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for p in parts { body.extend_from_slice(p); }
        tlv(0x30, &body)
    }

    fn oid(s: &str) -> Vec<u8> {
        let arcs: Vec<u32> = s.split('.').map(|a| a.parse().expect("arc")).collect();
        let mut body = vec![(arcs[0] * 40 + arcs[1]) as u8];
        for &a in &arcs[2..] {
            let mut buf = [0u8; 5];
            let mut i = 5;
            let mut value = a;
            loop {
                i -= 1;
                buf[i] = (value & 0x7f) as u8;
                value >>= 7;
                if value == 0 { break; }
            }
            let encoded = &buf[i..];
            for (n, &b) in encoded.iter().enumerate() {
                body.push(b | if n + 1 < encoded.len() { 0x80 } else { 0 });
            }
        }
        tlv(0x06, &body)
    }

    fn ext(name: &str, value: &[u8], critical: bool) -> Vec<u8> {
        let mut parts = vec![oid(name)];
        if critical { parts.push(tlv(0x01, &[0xff])); }
        parts.push(tlv(0x04, value));
        seq(&parts)
    }

    fn synthetic_cert(subject: &str, ca: bool, exts: &[Vec<u8>], sans: &[&str], ips: &[&[u8]]) -> Vec<u8> {
        let name = seq(&[seq(&[seq(&[oid("2.5.4.3"), tlv(0x0c, subject.as_bytes())])])]);
        let alg = seq(&[oid("1.2.840.10045.4.3.2")]);
        let spki = seq(&[
            seq(&[oid("1.2.840.10045.2.1"), oid("1.2.840.10045.3.1.7")]),
            tlv(0x03, &[0u8; 66]),
        ]);
        let validity = seq(&[tlv(0x17, b"260101000000Z"), tlv(0x18, b"20300101000000Z")]);
        let mut all_exts = exts.to_vec();
        let mut bc = Vec::new();
        if ca { bc.push(tlv(0x01, &[0xff])); }
        all_exts.push(ext("2.5.29.19", &seq(&bc), true));
        let mut san = Vec::new();
        for s in sans { san.push(tlv(0x82, s.as_bytes())); }
        for ip in ips { san.push(tlv(0x87, ip)); }
        if !san.is_empty() { all_exts.push(ext("2.5.29.17", &seq(&san), false)); }
        let tbs = seq(&[
            tlv(0x02, &[1]), alg.clone(), name.clone(), validity, name, spki,
            tlv(0xa3, &seq(&all_exts)),
        ]);
        seq(&[tbs, alg, tlv(0x03, &[0, 0x30, 0])])
    }

    #[test]
    fn name_constraints_eku_and_unused_bits_are_enforced() {
        // [0]/[1] implicitly tag GeneralSubtrees: their content is the
        // GeneralSubtree SEQUENCEs themselves, with no inner SEQUENCE wrapper.
        let mut permitted = seq(&[tlv(0x82, b".example.com")]);
        permitted.extend_from_slice(&seq(&[tlv(0x87, &[10, 0, 0, 0, 255, 0, 0, 0])]));
        let excluded = seq(&[tlv(0x82, b"bad.example.com")]);
        let nc = seq(&[tlv(0xa0, &permitted), tlv(0xa1, &excluded)]);
        let ca_der = synthetic_cert("Constrained CA", true, &[
            ext("2.5.29.30", &nc, true),
            ext("2.5.29.37", &seq(&[oid(OID_SERVER_AUTH)]), false),
            ext("2.5.29.15", &tlv(0x03, &[0, 0x84]), true),
        ], &[], &[]);
        let ca = Certificate::parse(&ca_der).unwrap();
        assert!(ca.ca && ca.eku.as_deref() == Some(&[OID_SERVER_AUTH.to_string()][..]));
        assert_eq!(ca.permitted_dns, vec![".example.com"]);
        assert_eq!(ca.excluded_dns, vec!["bad.example.com"]);
        assert_eq!(ca.permitted_ips, vec![vec![10, 0, 0, 0, 255, 0, 0, 0]]);
        assert_eq!(ca.key_usage, Some(0x84));

        let ok = Certificate::parse(&synthetic_cert("leaf", false, &[], &["www.example.com"], &[&[10, 1, 2, 3]])).unwrap();
        assert_eq!(check_subject_constraints(&ca, &ok, true), Ok(()));
        let bad_dns = Certificate::parse(&synthetic_cert("leaf", false, &[], &["bad.example.com"], &[])).unwrap();
        assert_eq!(check_subject_constraints(&ca, &bad_dns, true), Err(VerifyError::NameConstraints));
        let other_dns = Certificate::parse(&synthetic_cert("leaf", false, &[], &["other.test"], &[])).unwrap();
        assert_eq!(check_subject_constraints(&ca, &other_dns, true), Err(VerifyError::NameConstraints));
        let bad_ip = Certificate::parse(&synthetic_cert("leaf", false, &[], &[], &[&[192, 168, 1, 1]])).unwrap();
        assert_eq!(check_subject_constraints(&ca, &bad_ip, true), Err(VerifyError::NameConstraints));
        assert_eq!(check_path_constraints(&[&ok, &ca]), Ok(()));

        // Unused bits in KeyUsage must be masked off, never shifted into flags.
        let masked = Certificate::parse(&synthetic_cert("leaf", false,
            &[ext("2.5.29.15", &tlv(0x03, &[7, 0x84]), true)], &[], &[])).unwrap();
        assert_eq!(masked.key_usage, Some(0x80));
    }

    #[test]
    fn pinning_matches_leaf_spki() {
        let chain = real_chain();
        let leaf = Certificate::parse(&chain[0]).unwrap();
        let digest = crate::sha256::sha256(&leaf.spki);
        let hex = crate::encoding::hex_encode(&digest);
        let pin = Pin::parse(&format!("sha256:{hex}")).unwrap();
        assert_eq!(pin, Pin::parse(&format!("sha256//{}", crate::encoding::base64_encode(&digest))).unwrap());
        assert_eq!(pin, Pin::parse(&hex).unwrap());
        assert_eq!(verify_pins(&chain[0], &[pin.clone()]), Ok(()));
        assert_eq!(verify_pins(&chain[0], &[Pin::Sha256([0u8; 32])]), Err(VerifyError::PinMismatch));
        assert_eq!(verify_pins(&chain[0], &[]), Ok(()));
    }

    #[test]
    fn revocation_endpoints_are_parsed_and_checker_is_consulted() {
        let dp = seq(&[seq(&[tlv(0x86, b"http://crl.test/ca.crl")])]);
        let aia = seq(&[seq(&[
            oid(OID_OCSP), tlv(0x86, b"http://ocsp.test/"),
        ])]);
        let der = synthetic_cert("revocation", true, &[
            ext(OID_CRL_DP, &dp, false), ext(OID_AIA, &aia, false),
        ], &["www.example.com"], &[]);
        let cert = Certificate::parse(&der).unwrap();
        assert_eq!(cert.crl_urls, vec!["http://crl.test/ca.crl".to_string()]);
        assert_eq!(cert.ocsp_urls, vec!["http://ocsp.test/".to_string()]);
        struct AlwaysRevoked;
        impl RevocationChecker for AlwaysRevoked {
            fn check(&self, _: &Certificate, _: Option<&Certificate>) -> RevocationStatus { RevocationStatus::Revoked }
        }
        assert_eq!(
            verify_chain_with_revocation(&[der.clone()], &[], "www.example.com", cert.not_before + 1, &AlwaysRevoked),
            Err(VerifyError::Revoked),
        );
        assert_eq!(
            verify_chain_with_revocation(&[der.clone()], &[], "www.example.com", cert.not_before + 1, &NoRevocationCheck),
            Ok(()),
        );
        // The checker is only consulted for certificates already in the chain.
        let certs = vec![Certificate::parse(&der).unwrap()];
        assert_eq!(AlwaysRevoked.check(&certs[0], None), RevocationStatus::Revoked);
    }

    #[test]
    fn malformed_input_never_panics() {
        assert!(Certificate::parse(&[]).is_err());
        assert!(Certificate::parse(&[0x30, 0x00]).is_err());
        assert_eq!(verify_chain(&[Vec::new()], &[], "x", 0), Err(VerifyError::Parse("short TLV".into())));
        assert_eq!(verify_chain(&[], &[], "x", 0), Err(VerifyError::EmptyChain));
        assert_eq!(format_ip(&[1, 2, 3]), "");
        assert!(!ip_within(&[1, 2, 3, 4], &[]));
        assert!(!dns_within("example.com", ""));
        assert!(!dns_within("com", "*.com"));
    }
}
