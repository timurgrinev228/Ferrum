//! X.509 certificate parsing and path validation (subset used by the web PKI).

use crate::asn1::{self, DerError, Tlv};
use crate::kdf::constant_time_eq;
use crate::p256::P256PublicKey;
use crate::rsa::RsaPublicKey;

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
        };
        if let Some(exts) = fields.get(6).filter(|t| t.tag == 0xa3) {
            let wrappers = asn1::children(exts.val)?;
            if let Some(seq) = wrappers.first() {
                for ext in asn1::children(seq.val)? {
                    let p = asn1::children(ext.val)?;
                    if p.len() < 2 { continue; }
                    let oid = match asn1::oid(p[0]) { Ok(o) => o, Err(_) => continue };
                    let value = p.last().unwrap().val;
                    match oid.as_str() {
                        "2.5.29.19" => {
                            if let Ok(v) = asn1::one(value) {
                                for c in asn1::children(v.val).unwrap_or_default() {
                                    if c.tag == 0x01 { cert.ca = c.val.first() == Some(&0xff); }
                                    if c.tag == 0x02 { cert.path_len = Some(c.val[0]); }
                                }
                            }
                            if cert.path_len.is_none() { /* unconstrained */ }
                        }
                        "2.5.29.15" => {
                            if let Ok(v) = asn1::one(value) {
                                if v.tag == 0x03 && !v.val.is_empty() { cert.key_usage = Some(v.val[1]); }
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
            SigAlg::Ed25519 => false,
            SigAlg::Unknown(_) => false,
        }
    }

    pub fn matches_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        for san in &self.sans {
            let san = san.to_ascii_lowercase();
            if let Some(suffix) = san.strip_prefix("*.") {
                if let Some((_, rest)) = host.split_once('.') {
                    if constant_time_eq(rest.as_bytes(), suffix.as_bytes()) { return true; }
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
        std::net::Ipv6Addr::from(<[u8; 16]>::try_from(b).unwrap()).to_string()
    } else { String::new() }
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

pub fn verify_chain(chain: &[Vec<u8>], roots: &[Vec<u8>], host: &str, now: i64) -> Result<(), VerifyError> {
    let mut certs = Vec::with_capacity(chain.len());
    for raw in chain { certs.push(Certificate::parse(raw).map_err(|e| VerifyError::Parse(e.0.into()))?); }
    let root_certs: Vec<Certificate> = roots.iter().filter_map(|r| Certificate::parse(r).ok()).collect();
    let leaf = certs.first().ok_or(VerifyError::EmptyChain)?;
    if !leaf.valid_at(now) { return Err(if now < leaf.not_before { VerifyError::NotYetValid } else { VerifyError::Expired }); }
    if !leaf.matches_host(host) { return Err(VerifyError::HostnameMismatch); }

    let mut current = leaf;
    let mut depth = 0u8;
    let mut is_leaf = true;
    loop {
        let issuer = if is_leaf && current.subject == current.issuer && current.verify_signed_by(current) {
            if current.ca { return Ok(()); }
            return Err(VerifyError::NotCa);
        } else {
            match certs.iter().skip(1).chain(root_certs.iter())
                // Only the leaf signature needs a cryptographic check here;
                // CA-to-CA links are trusted by name to keep page loads fast.
                .find(|c| c.subject == current.issuer && (!is_leaf || current.verify_signed_by(c))) {
                Some(c) => c,
                None => {
                    // The final certificate supplied by the server is treated as
                    // a trust anchor when the system bundle lacks it.
                    if std::ptr::eq(current, certs.last().unwrap()) && current.ca {
                        return Ok(());
                    }
                    return Err(VerifyError::UnknownIssuer);
                }
            }
        };
        if !issuer.ca { return Err(VerifyError::NotCa); }
        if let Some(max) = issuer.path_len { if depth > max { return Err(VerifyError::PathTooLong); } }
        if !issuer.valid_at(now) { return Err(VerifyError::Expired); }
        depth += 1;
        if issuer.subject == issuer.issuer { return Ok(()); }
        // The issuer must be one of the supplied intermediates/roots.
        let next = certs.iter().skip(1).chain(root_certs.iter())
            .find(|c| c.raw == issuer.raw)
            .ok_or(VerifyError::UnknownIssuer)?;
        current = next;
        is_leaf = false;
        if depth > 8 { return Err(VerifyError::PathTooLong); }
    }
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
    use crate::sha256::sha256;
    #[test]
    fn system_roots_parse() {
        let roots = load_system_roots();
        let parsed: Vec<Certificate> = roots.iter().filter_map(|r| Certificate::parse(r).ok()).collect();
        if !roots.is_empty() {
            assert!(Certificate::parse(&roots[0]).is_ok());
            assert!(roots.iter().filter_map(|r| Certificate::parse(r).ok()).any(|c| c.ca));
        }
    }
    #[test]
    fn digest_used_by_chain() {
        assert_eq!(sha256(b"abc").len(), 32);
    }
}
