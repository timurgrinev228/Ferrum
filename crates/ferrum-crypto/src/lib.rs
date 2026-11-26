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
pub mod random;
pub mod rsa;
pub mod sha256;
pub mod x25519;
pub mod x509;

pub use aes::Aes;
pub use chacha::ChaCha20Poly1305;
pub use gcm::AesGcm;
pub use kdf::{hkdf_expand_label, hmac_sha256};
pub use sha256::sha256;
pub use x25519::{X25519_BASEPOINT, x25519};
pub use x509::{Certificate, VerifyError, load_system_roots, verify_chain};
