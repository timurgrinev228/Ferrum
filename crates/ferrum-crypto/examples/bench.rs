//! Micro-benchmarks for ferrum-crypto. Run with:
//! `cargo run -p ferrum-crypto --release --example bench`

use std::hint::black_box;
use std::time::Instant;

use ferrum_crypto::encoding::hex_decode;
use ferrum_crypto::{
    Aes, AesGcm, ChaCha20Poly1305, P256PublicKey, RsaPublicKey, Sha256, hkdf_expand_label,
    hmac_sha256, pbkdf2_sha256, sha224, sha256, sha384, sha512, spki_from_certificate, x25519,
    X25519_BASEPOINT,
};

const DATA_LEN: usize = 16 * 1024;

fn bench<R>(label: &str, iters: u32, bytes: usize, mut op: impl FnMut() -> R) {
    black_box(op());
    let start = Instant::now();
    for _ in 0..iters {
        black_box(op());
    }
    let elapsed = start.elapsed();
    let ns = elapsed.as_nanos() as f64 / iters as f64;
    if bytes == 0 {
        println!("{label:<26} {ns:>10.0} ns/op");
    } else {
        let mib = (bytes as f64 * iters as f64 / elapsed.as_secs_f64()) / (1024.0 * 1024.0);
        println!("{label:<26} {ns:>10.0} ns/op  {mib:>8.1} MiB/s");
    }
}

fn main() {
    let data: Vec<u8> = (0..DATA_LEN).map(|i| (i % 251) as u8).collect();
    println!("ferrum-crypto bench ({} bytes payload)\n", data.len());

    println!("-- hashes / KDF --");
    bench("sha256", 300, data.len(), || sha256(black_box(&data)));
    bench("sha224", 300, data.len(), || sha224(black_box(&data)));
    bench("sha384", 200, data.len(), || sha384(black_box(&data)));
    bench("sha512", 200, data.len(), || sha512(black_box(&data)));
    bench("sha256 streaming", 200, data.len(), || {
        let mut h = Sha256::new();
        for chunk in data.chunks(777) {
            h.update(black_box(chunk));
        }
        black_box(h.finish())
    });
    bench("hmac-sha256", 200, data.len(), || {
        hmac_sha256(black_box(b"bench-key"), black_box(&data))
    });
    bench("hkdf-expand-label", 300, 32, || {
        hkdf_expand_label(black_box(&[0x42; 32]), "bench", b"ctx", 32)
    });
    bench("pbkdf2-sha256 x200", 30, 32, || {
        pbkdf2_sha256(black_box(b"password"), b"salt", 200, 32)
    });

    println!("\n-- ciphers / key exchange --");
    let aes = Aes::new(&[0x13; 16]).unwrap();
    let block = [0x37u8; 16];
    bench("aes-128 encrypt", 1000, 16, || aes.encrypt(black_box(&block)));

    let gcm = AesGcm::new(&[0x23; 16]).unwrap();
    let gcm_nonce = [0x01u8; 12];
    let aad = b"ferrum-bench";
    bench("aes-128-gcm roundtrip", 200, data.len(), || {
        let mut tag = [0u8; 16];
        let ct = gcm.encrypt(&gcm_nonce, aad, black_box(&data), &mut tag);
        black_box(gcm.decrypt(&gcm_nonce, aad, &ct, &tag));
    });

    let chacha = ChaCha20Poly1305::new(&[0x31; 32]);
    let cc_nonce = [0x02u8; 12];
    bench("chacha20-poly1305 roundtrip", 200, data.len(), || {
        let mut tag = [0u8; 16];
        let ct = chacha.encrypt(&cc_nonce, aad, black_box(&data), &mut tag);
        black_box(chacha.decrypt(&cc_nonce, aad, &ct, &tag));
    });

    let scalar = [0x07u8; 32];
    bench("x25519", 100, 32, || x25519(black_box(&scalar), &X25519_BASEPOINT));

    println!("\n-- signature verification --");
    let cert = hex_decode(include_str!("../tests/data/cert.hex").trim()).unwrap();
    let spki = spki_from_certificate(&cert).unwrap();

    let ecdsa_sig = hex_decode("3045022100e23dd816a53d3e101109df7fc70d2cd82407c1683e9ca0d699916dd3612891d7022068daa42a2ed42caffbe387cbcb5aab49533df8d95b54e9fd0b65994d517b0fb9").unwrap();
    let transcript = hex_decode("3f1f4fa4b464139b3db3c3db2d2be6e8956e136f1413b7ca495d0329500c691e").unwrap();
    let mut ecdsa_msg = vec![0x20u8; 64];
    ecdsa_msg.extend_from_slice(b"TLS 1.3, server CertificateVerify");
    ecdsa_msg.push(0);
    ecdsa_msg.extend_from_slice(&transcript);
    let p256 = P256PublicKey::from_spki(&spki).unwrap();
    println!("ecdsa-p256 vector valid: {}", p256.verify_sha256(&ecdsa_msg, &ecdsa_sig));
    bench("ecdsa-p256 verify", 3, 0, || {
        black_box(p256.verify_sha256(black_box(&ecdsa_msg), black_box(&ecdsa_sig)))
    });

    let rsa_cert = hex_decode("3082030f308201f7a00302010202144c391d95f4367cc4104f9afd7c742379dd0ead78300d06092a864886f70d01010b050030173115301306035504030c0c62617479612d736572766572301e170d3236303931373132323334335a170d3237303931373132323334335a30173115301306035504030c0c62617479612d73657276657230820122300d06092a864886f70d01010105000382010f003082010a0282010100cecd342b354242509342a188d1079b4442e8c3fbfd657554944fe87f901d3986b4f6081bcac29c8b5174d710d2174ef3115688898e9e2cbe4a497f85ff3b2da12c73927510c8ef562952ef27d248ecb944d4f302beb75c79af0933f466f15954f6c376ab0cf1ea6445452e389f156eb7bccf2bb8bda82e1be94aa8be7d88bf75607eb27a78cb96e3cf7f28a5768bdebf60ee823cb1371903a7d5cd1945c1bb5619a4de6b1ed95d984380e87073821c285e8ee8d77ed56486f6b21c30157f012531d782ce338547ab6130945f44a62694e0b4ced8d306353f52a1a171d7362d77edd22a428ed40086c49c234e030259c517844c290dc3413fba9be25cf03e30d70203010001a3533051301d0603551d0e04160414f2eb6b64b7b33bb28b338bd81cfa3875ce595194301f0603551d23041830168014f2eb6b64b7b33bb28b338bd81cfa3875ce595194300f0603551d130101ff040530030101ff300d06092a864886f70d01010b050003820101008f22e86199a2ef587299e75468aa75263143a17257248a318e89f1b496e9f84576b66aa59ebe8593af1f49e0570e2133f0023e970bf6316fb852d339d14d4ca90a8c98e492f91c3d7be5c6b7d7b53e1e0fe75bcc73b8d9d505e4996d64893adf669b0e1cc2102d817230193720e2448b892d415df582ee8fb6009a2a919ca2f8d9fbe915baa831e24cc5ae88ff19d39f7ce698e04eb12e29444dba7cb2e7a54852c40427e60e53e0e4805fefd87e24fe7e95ed1864498261c1e8ac91221b693920537b8df8a989e1f2d136cd57a5f786e1c916a85a0b66582c116e4e14e25cd2373b94cfe3149753dc57529f7821f45f0bfa4918abd74edc6447e11b8f251a79").unwrap();
    let rsa_sig = hex_decode("c077f15320b2c4557cb451f7e827f36b6d796abc52a4da917dd8df9573908644f22595b409cea59af769104c714d3fd3b8f8bf0ff60c76943effb009babc4d56d2f311a5c8b3894289be9391d34a14963285440084c9635928434a9e5077ea8858d902a437eee9146e68ceae6a313f2058635dee6433f8c2bd81dcbafa6a45bcab2a42c1d35b4624f641a1c3219719e5f5f909406968a3b0b42e2a432ea903dd7fa65f0be051e91244e01cdda76640b5e193e6b4a486718e5d4297c8ebb5004c5c7807aa09c463edeb732cfe9fc425c39e063aae8f2dd604c3cffe88ace12a0a849bbacd11d2b3d62a4f42aa0cef0ed53c998033a32f9d9a9b505b4a1fefea5c").unwrap();
    let rsa_msg = hex_decode("20202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020202020544c5320312e332c2073657276657220436572746966696361746556657269667900f3d10da0504635305fd54e819496b8ab087392d5f315d962bd801c904ea7fc81").unwrap();
    let rsa_spki = spki_from_certificate(&rsa_cert).unwrap();
    let rsa = RsaPublicKey::from_spki(&rsa_spki).unwrap();
    println!("rsa-pss vector valid: {}", rsa.verify_pss_sha256(&rsa_msg, &rsa_sig, 32));
    bench("rsa-2048 pss verify", 1, 0, || {
        black_box(rsa.verify_pss_sha256(black_box(&rsa_msg), black_box(&rsa_sig), 32))
    });
}
