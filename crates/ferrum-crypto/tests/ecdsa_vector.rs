//! ECDSA P-256 verification against a real TLS CertificateVerify signature.

use ferrum_crypto::encoding::hex_decode;
use ferrum_crypto::verify_signature;

#[test]
fn tls_certificate_verify_signature() {
    // Leaf certificate from an example.com TLS 1.3 handshake.
    let cert = hex_decode(include_str!("data/cert.hex").trim()).unwrap();
    // CertificateVerify signature (ecdsa_secp256r1_sha256).
    let sig = hex_decode("3045022100e23dd816a53d3e101109df7fc70d2cd82407c1683e9ca0d699916dd3612891d7022068daa42a2ed42caffbe387cbcb5aab49533df8d95b54e9fd0b65994d517b0fb9").unwrap();
    let spki = ferrum_crypto::spki_from_certificate(&cert).unwrap();
    let transcript_hash = hex_decode("3f1f4fa4b464139b3db3c3db2d2be6e8956e136f1413b7ca495d0329500c691e").unwrap();
    let mut msg = vec![0x20u8; 64];
    msg.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    msg.push(0);
    msg.extend_from_slice(&transcript_hash);
    assert!(verify_signature(&spki, 0x0403, &msg, &sig));
}
