//! Public QUIC secret export API, exercised without a network peer.

use ferrum_crypto::encoding::hex_decode;
use ferrum_crypto::kdf::hkdf_expand_label;
use ferrum_tls::{
    derive_quic_secrets, export_quic_secrets, export_quic_secrets_for, hkdf_expand_label_quic,
    quic_initial_secrets, QuicSecretInput, Suite, QUIC_V1_INITIAL_SALT,
};

fn h(s: &str) -> Vec<u8> { hex_decode(s).expect("valid hex") }

#[test]
fn rfc9001_initial_export() {
    let cid = h("8394c8f03e515708");
    let (client, server) = quic_initial_secrets(&cid, None);
    assert_eq!(client.as_slice(), h("c00cf151ca5be075ed0ebfb5c80323c42d6b7db67881289af4008f1f6c357aea").as_slice());
    assert_eq!(server.as_slice(), h("3c199828fd139efd216c155ad844cc81fb82fa8d7446fa7d78be803acdda951b").as_slice());

    let secrets = export_quic_secrets_for(&QuicSecretInput {
        destination_connection_id: &cid,
        initial_salt: None,
        client_early_traffic_secret: None,
        client_handshake_traffic_secret: &[1u8; 32],
        server_handshake_traffic_secret: &[2u8; 32],
        client_application_traffic_secret: &[3u8; 32],
        server_application_traffic_secret: &[4u8; 32],
        suite: Suite::Aes128Gcm,
    }).unwrap();
    assert_eq!(secrets.initial.client.as_ref().unwrap().secret, client);
    assert_eq!(secrets.initial.client.as_ref().unwrap().key, h("1f369613dd76d5467730efcbe3b1a22d"));
    assert_eq!(secrets.initial.client.as_ref().unwrap().iv, h("fa044b2f42a3fd3b46fb255c"));
    assert_eq!(secrets.initial.client.as_ref().unwrap().hp, h("9f50449e04a0e810283a1e9933adedd2"));
    assert_eq!(secrets.initial.server.as_ref().unwrap().key, h("cf3a5331653c364c88f0f379b6067e37"));
    assert_eq!(secrets.initial.server.as_ref().unwrap().iv, h("0ac1493ca1905853b0bba03e"));
    assert_eq!(secrets.initial.server.as_ref().unwrap().hp, h("c206b8d9b9f0f37644430b490eeaa314"));
    assert!(secrets.early_data.client.is_none());
    assert_eq!(secrets.suite, Some(Suite::Aes128Gcm));

    // The zero-argument bridge used by h3 returns raw traffic secrets.
    let raw = export_quic_secrets().expect("cached secrets");
    assert_eq!(raw.initial, Some(client));
    assert_eq!(raw.handshake, Some([1u8; 32]));
    assert_eq!(raw.one_rtt, Some([3u8; 32]));
    assert_eq!(raw.early, None);
}

#[test]
fn handshake_and_one_rtt_keys_follow_quic_labels() {
    let c_hs = [0x11u8; 32];
    let s_hs = [0x22u8; 32];
    let c_ap = [0x33u8; 32];
    let s_ap = [0x44u8; 32];
    let early = [0x55u8; 32];
    let secrets = export_quic_secrets_for(&QuicSecretInput {
        destination_connection_id: &[],
        initial_salt: Some(&QUIC_V1_INITIAL_SALT),
        client_early_traffic_secret: Some(&early),
        client_handshake_traffic_secret: &c_hs,
        server_handshake_traffic_secret: &s_hs,
        client_application_traffic_secret: &c_ap,
        server_application_traffic_secret: &s_ap,
        suite: Suite::ChaCha20Poly1305,
    }).unwrap();

    let check = |secret: &[u8], keys: &ferrum_tls::QuicPacketKeys| {
        assert_eq!(keys.secret, secret);
        assert_eq!(keys.key, hkdf_expand_label(secret, "quic key", &[], 32));
        assert_eq!(keys.iv, hkdf_expand_label(secret, "quic iv", &[], 12));
        assert_eq!(keys.hp, hkdf_expand_label(secret, "quic hp", &[], 16));
    };
    check(&c_hs, secrets.handshake.client.as_ref().unwrap());
    check(&s_hs, secrets.handshake.server.as_ref().unwrap());
    check(&c_ap, secrets.one_rtt.client.as_ref().unwrap());
    check(&s_ap, secrets.one_rtt.server.as_ref().unwrap());
    check(&early, secrets.early_data.client.as_ref().unwrap());
    // QUIC 0-RTT is client-only.
    assert!(secrets.early_data.server.is_none());
}

#[test]
fn exported_prefix_helper_is_distinct() {
    let secret = [7u8; 32];
    assert_ne!(
        hkdf_expand_label_quic(&secret, "key", &[], 16),
        hkdf_expand_label(&secret, "key", &[], 16),
    );
    assert_ne!(
        hkdf_expand_label_quic(&secret, "key", &[], 16),
        hkdf_expand_label(&secret, "quic key", &[], 16),
    );
}

#[test]
fn rejects_wrong_secret_length() {
    let err = derive_quic_secrets(&QuicSecretInput {
        destination_connection_id: &[],
        initial_salt: None,
        client_early_traffic_secret: None,
        client_handshake_traffic_secret: &[0u8; 31],
        server_handshake_traffic_secret: &[0u8; 32],
        client_application_traffic_secret: &[0u8; 32],
        server_application_traffic_secret: &[0u8; 32],
        suite: Suite::Aes128Gcm,
    }).unwrap_err();
    assert!(format!("{err:?}").contains("32 bytes"));
}
