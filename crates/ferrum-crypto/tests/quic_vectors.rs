//! RFC 9001 Appendix A.1 key-derivation vectors and runtime-dispatched SIMD.

use ferrum_crypto::encoding::hex_decode;
use ferrum_crypto::kdf::{hkdf_expand_label, hkdf_expand_label_quic, hkdf_extract, hkdf_expand};

fn h(s: &str) -> Vec<u8> { hex_decode(s).expect("valid hex") }

#[test]
fn rfc9001_initial_keys() {
    let salt = h("38762cf7f55934b34d179ae6a4c80cadccbb7f0a");
    let cid = h("8394c8f03e515708");
    let initial = hkdf_extract(&salt, &cid);
    assert_eq!(initial.as_slice(), h("7db5df06e7a69e432496adedb00851923595221596ae2ae9fb8115c1e9ed0a44").as_slice());

    let client = hkdf_expand_label(&initial, "client in", &[], 32);
    assert_eq!(client, h("c00cf151ca5be075ed0ebfb5c80323c42d6b7db67881289af4008f1f6c357aea"));
    assert_eq!(hkdf_expand_label(&client, "quic key", &[], 16), h("1f369613dd76d5467730efcbe3b1a22d"));
    assert_eq!(hkdf_expand_label(&client, "quic iv", &[], 12), h("fa044b2f42a3fd3b46fb255c"));
    assert_eq!(hkdf_expand_label(&client, "quic hp", &[], 16), h("9f50449e04a0e810283a1e9933adedd2"));

    let server = hkdf_expand_label(&initial, "server in", &[], 32);
    assert_eq!(server, h("3c199828fd139efd216c155ad844cc81fb82fa8d7446fa7d78be803acdda951b"));
    assert_eq!(hkdf_expand_label(&server, "quic key", &[], 16), h("cf3a5331653c364c88f0f379b6067e37"));
    assert_eq!(hkdf_expand_label(&server, "quic iv", &[], 12), h("0ac1493ca1905853b0bba03e"));
    assert_eq!(hkdf_expand_label(&server, "quic hp", &[], 16), h("c206b8d9b9f0f37644430b490eeaa314"));
}

#[test]
fn quic_prefix_helper_uses_quic_label_space() {
    let secret = [0x42u8; 32];
    let mut info = vec![0, 16, 8];
    info.extend_from_slice(b"quic key");
    info.push(0);
    assert_eq!(hkdf_expand_label_quic(&secret, "key", &[], 16), hkdf_expand(&secret, &info, 16));
    assert_ne!(
        hkdf_expand_label_quic(&secret, "key", &[], 16),
        hkdf_expand_label(&secret, "key", &[], 16),
    );
}
