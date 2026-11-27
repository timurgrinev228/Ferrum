//! Ferrum's cryptography: every primitive is implemented in this crate.
//! No OpenSSL, ring, rustls or other crypto dependency is used.
//!
//! Includes SHA-2, HMAC/HKDF/PBKDF2, AES, AES-GCM, ChaCha20-Poly1305,
//! X25519, a big integer, RSA, ECDSA P-256, DER and X.509 path validation.

pub mod aes;
pub mod asn1;
pub mod bigint;
pub mod chacha;
pub mod encoding;
pub mod gcm;
pub mod kdf;
pub mod p256;
pub mod p384;
pub mod random;
pub mod rsa;
pub mod simd;
pub mod sha256;
pub mod sha512;
pub mod x25519;
pub mod x509;

pub use aes::Aes;
pub use chacha::ChaCha20Poly1305;
pub use gcm::AesGcm;
pub use kdf::{hkdf_expand_label, hmac_sha256, pbkdf2_sha256};
pub use p256::P256PublicKey;
pub use rsa::RsaPublicKey;
pub use sha256::{Sha256, sha224, sha256};
pub use sha512::{sha384, sha512};
pub use x25519::{X25519_BASEPOINT, x25519};
pub use x509::{Certificate, VerifyError, load_system_roots, verify_chain};

/// Extract the DER SubjectPublicKeyInfo from a DER X.509 certificate.
pub fn spki_from_certificate(cert_der: &[u8]) -> Option<Vec<u8>> {
    let t = asn1::one(cert_der).ok()?;
    let top = asn1::children(t.val).ok()?;
    let mut fields = asn1::children(top.first()?.val).ok()?;
    if fields.first()?.tag == 0xa0 { fields.remove(0); }
    Some(fields.get(5)?.raw.to_vec())
}

/// Verify a raw TLS-style signature over `msg` with a DER SubjectPublicKeyInfo.
/// `scheme` uses the TLS SignatureScheme registry (e.g. 0x0403 = P-256 SHA-256).
pub fn verify_signature(spki: &[u8], scheme: u16, msg: &[u8], sig: &[u8]) -> bool {
    match scheme {
        0x0403 => p256::P256PublicKey::from_spki(spki).map(|k| k.verify_sha256(msg, sig)).unwrap_or(false),
        0x0503 => p384::P384PublicKey::from_spki(spki).map(|k| k.verify_sha384(msg, sig)).unwrap_or(false),
        0x0401 => rsa::RsaPublicKey::from_spki(spki).map(|k| k.verify_pkcs1v15_sha256(msg, sig)).unwrap_or(false),
        0x0804 => rsa::RsaPublicKey::from_spki(spki).map(|k| k.verify_pss_sha256(msg, sig, 32)).unwrap_or(false),
        _ => false,
    }
}
