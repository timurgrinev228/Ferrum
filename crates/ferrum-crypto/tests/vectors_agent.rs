//! Standard RFC test vectors for ferrum-crypto primitives.
//!
//! Sources: RFC 7516 (AES-GCM), RFC 8439 (ChaCha20-Poly1305),
//! FIPS 180-4 / RFC 6234 (SHA-2), RFC 4231 (HMAC), RFC 5869 (HKDF),
//! RFC 7914 (PBKDF2-HMAC-SHA256), RFC 6979 (ECDSA P-256/P-384),
//! RFC 7515 (RSASSA-PKCS1-v1_5).

use ferrum_crypto::encoding::hex_decode;
use ferrum_crypto::{AesGcm, ChaCha20Poly1305};

fn h(s: &str) -> Vec<u8> {
    hex_decode(s).expect("valid hex vector")
}

// ---------- minimal DER writers, enough to build SPKI/signature vectors ----------

fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if body.len() < 128 {
        out.push(body.len() as u8);
    } else {
        let len = body.len().to_be_bytes();
        let start = len.iter().position(|&b| b != 0).unwrap_or(len.len() - 1);
        out.push(0x80 | (len.len() - start) as u8);
        out.extend_from_slice(&len[start..]);
    }
    out.extend_from_slice(body);
    out
}

fn der_int(raw: &[u8]) -> Vec<u8> {
    let mut v = raw;
    while v.len() > 1 && v[0] == 0 {
        v = &v[1..];
    }
    let mut body = Vec::with_capacity(v.len() + 1);
    if v[0] & 0x80 != 0 {
        body.push(0);
    }
    body.extend_from_slice(v);
    der(0x02, &body)
}

fn ecdsa_spki(sig_oid: &[u8], curve_oid: &[u8], point: &[u8]) -> Vec<u8> {
    let alg = der(0x30, &[der(0x06, sig_oid), der(0x06, curve_oid)].concat());
    let bits = der(0x03, &[vec![0], point.to_vec()].concat());
    der(0x30, &[alg, bits].concat())
}

fn ecdsa_sig(r: &[u8], s: &[u8]) -> Vec<u8> {
    der(0x30, &[der_int(r), der_int(s)].concat())
}

// ---------- AES-GCM: RFC 7516 Appendix A.1 ----------

#[test]
fn aes_256_gcm_rfc7516() {
    let key = h("b1a1f480548fe1733fb403ff6b9ad4f68a076e5b702e22692f82cb2e7aea40fc");
    let iv = h("e3c575fc02dbe944b4e14ddb");
    let aad = b"eyJhbGciOiJSU0EtT0FFUCIsImVuYyI6IkEyNTZHQ00ifQ";
    let pt = b"The true sign of intelligence is not knowledge but imagination.";
    let expected_ct = h("e5eca6f135bf73c4ae2b496d277ae9608cce783433ed300bbedbba506f68328e2fa73b3db57fc4152852f2207b8fa8e249d8b0908af76a3c10cda06d403fc0");
    let expected_tag = h("5c5068318519a1d7ad65dbd3885bd291");

    let gcm = AesGcm::new(&key).unwrap();
    let mut tag = [0u8; 16];
    let ct = gcm.encrypt(&iv, aad, pt, &mut tag);
    assert_eq!(ct, expected_ct);
    assert_eq!(&tag[..], &expected_tag[..]);
    assert_eq!(gcm.decrypt(&iv, aad, &ct, &tag).unwrap(), pt);

    let mut bad = tag;
    bad[0] ^= 1;
    assert!(gcm.decrypt(&iv, aad, &ct, &bad).is_none());
    assert!(gcm.decrypt(&iv, b"", &ct, &tag).is_none());
}

// ---------- ChaCha20-Poly1305: RFC 8439 Section 2.8.2 ----------

#[test]
fn chacha20_poly1305_rfc8439() {
    let key = h("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
    let nonce = h("070000004041424344454647");
    let aad = h("50515253c0c1c2c3c4c5c6c7");
    let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let expected_ct = h("d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116");
    let expected_tag = h("1ae10b594f09e26a7e902ecbd0600691");

    let key: [u8; 32] = key.try_into().unwrap();
    let nonce: [u8; 12] = nonce.try_into().unwrap();
    let cipher = ChaCha20Poly1305::new(&key);
    let mut tag = [0u8; 16];
    let ct = cipher.encrypt(&nonce, &aad, pt, &mut tag);
    assert_eq!(ct, expected_ct);
    assert_eq!(&tag[..], &expected_tag[..]);
    assert_eq!(cipher.decrypt(&nonce, &aad, &ct, &tag).unwrap(), pt);

    let mut bad = tag;
    bad[15] ^= 1;
    assert!(cipher.decrypt(&nonce, &aad, &ct, &bad).is_none());
}

// ---------- SHA-256 / SHA-384: FIPS 180-4 ----------

#[test]
fn sha256_fips_vectors() {
    assert_eq!(&ferrum_crypto::sha256(b"")[..], &h("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")[..]);
    assert_eq!(&ferrum_crypto::sha256(b"abc")[..], &h("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")[..]);
    assert_eq!(
        &ferrum_crypto::sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")[..],
        &h("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")[..]
    );

    let long = vec![b'a'; 1_000_000];
    assert_eq!(&ferrum_crypto::sha256(&long)[..], &h("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0")[..]);

    // Incremental API must match the one-shot digest.
    let mut hasher = ferrum_crypto::Sha256::new();
    hasher.update(b"ab");
    hasher.update(b"c");
    assert_eq!(&hasher.finish()[..], &ferrum_crypto::sha256(b"abc")[..]);
}

#[test]
fn sha384_fips_vectors() {
    assert_eq!(&ferrum_crypto::sha384(b"")[..], &h("38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b")[..]);
    assert_eq!(&ferrum_crypto::sha384(b"abc")[..], &h("cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7")[..]);
    assert_eq!(
        &ferrum_crypto::sha384(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")[..],
        &h("3391fdddfc8dc7393707a65b1b4709397cf8b1d162af05abfe8f450de5f36bc6b0455a8520bc4e6f5fe95b1fe3c8452b")[..]
    );
    let long = vec![b'a'; 1_000_000];
    assert_eq!(&ferrum_crypto::sha384(&long)[..], &h("9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985")[..]);
}

// ---------- HMAC-SHA256: RFC 4231 ----------

#[test]
fn hmac_sha256_rfc4231() {
    use ferrum_crypto::hmac_sha256;

    let cases: &[(&[u8], &[u8], &str)] = &[
        (&[0x0b; 20], b"Hi There", "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
        (b"Jefe", b"what do ya want for nothing?", "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
        (&[0xaa; 20], &[0xdd; 50], "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"),
        (
            &h("0102030405060708090a0b0c0d0e0f10111213141516171819"),
            &[0xcd; 50],
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
        ),
        (
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First",
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
        ),
        (
            &[0xaa; 131],
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.",
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
        ),
    ];
    for (key, data, want) in cases {
        assert_eq!(&hmac_sha256(key, data)[..], &h(want)[..]);
    }

    // RFC 4231 test case 5 specifies a 128-bit truncation.
    let mac = hmac_sha256(&[0x0c; 20], b"Test With Truncation");
    assert_eq!(&mac[..16], &h("a3b6167473100ee06e0c796c2955552b")[..]);
}

// ---------- HKDF-SHA256: RFC 5869 Appendix A.1-A.3 ----------

#[test]
fn hkdf_sha256_rfc5869() {
    use ferrum_crypto::kdf::{hkdf_expand, hkdf_extract};

    let ikm1 = [0x0b; 22];
    let salt1 = h("000102030405060708090a0b0c");
    let info1 = h("f0f1f2f3f4f5f6f7f8f9");
    let prk1 = h("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5");
    let okm1 = h("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865");
    assert_eq!(&hkdf_extract(&salt1, &ikm1)[..], &prk1[..]);
    assert_eq!(hkdf_expand(&prk1, &info1, 42), okm1);

    let ikm2: Vec<u8> = (0x00..=0x4f).collect();
    let salt2: Vec<u8> = (0x60..=0xaf).collect();
    let info2: Vec<u8> = (0xb0..=0xff).collect();
    let prk2 = h("06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244");
    let okm2 = h("b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87");
    assert_eq!(&hkdf_extract(&salt2, &ikm2)[..], &prk2[..]);
    assert_eq!(hkdf_expand(&prk2, &info2, 82), okm2);

    let prk3 = h("19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04");
    let okm3 = h("8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8");
    assert_eq!(&hkdf_extract(b"", &ikm1)[..], &prk3[..]);
    assert_eq!(hkdf_expand(&prk3, b"", 42), okm3);
}

// ---------- PBKDF2-HMAC-SHA256: RFC 7914 Section 11 ----------

#[test]
fn pbkdf2_sha256_rfc7914() {
    use ferrum_crypto::pbkdf2_sha256;

    assert_eq!(
        pbkdf2_sha256(b"passwd", b"salt", 1, 64),
        h("55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783")
    );
    assert_eq!(
        pbkdf2_sha256(b"Password", b"NaCl", 80000, 64),
        h("4ddcd8f60b98be21830cee5ef22701f9641a4418d04c0414aeff08876b34ab56a1d425a1225833549adb841b51c9b3176a272bdebba1d078478f62b397f33c8d")
    );
}

// ---------- ECDSA P-256: RFC 6979 A.2.5 (SHA-256, "sample") ----------

#[test]
fn ecdsa_p256_rfc6979() {
    let spki = ecdsa_spki(
        &h("2a8648ce3d040302"),
        &h("2a8648ce3d030107"),
        &h(concat!(
            "04",
            "60fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6",
            "7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299"
        )),
    );
    let key = ferrum_crypto::p256::P256PublicKey::from_spki(&spki).unwrap();
    let sig = ecdsa_sig(
        &h("efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716"),
        &h("f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8"),
    );
    assert!(key.verify_sha256(b"sample", &sig));
    assert!(ferrum_crypto::verify_signature(&spki, 0x0403, b"sample", &sig));
    assert!(!key.verify_sha256(b"tampered", &sig));
}

// ---------- ECDSA P-384: RFC 6979 A.2.6 (SHA-384, "sample") ----------

#[test]
fn ecdsa_p384_rfc6979() {
    let spki = ecdsa_spki(
        &h("2a8648ce3d040303"),
        &h("2b81040022"),
        &h(concat!(
            "04",
            "ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64",
            "def8f0ea9055866064a254515480bc13",
            "8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1",
            "288b231c3ae0d4fe7344fd2533264720"
        )),
    );
    let key = ferrum_crypto::p384::P384PublicKey::from_spki(&spki).unwrap();
    let sig = ecdsa_sig(
        &h("94edbb92a5ecb8aad4736e56c691916b3f88140666ce9fa73d64c4ea95ad133c81a648152e44acf96e36dd1e80fabe46"),
        &h("99ef4aeb15f178cea1fe40db2603138f130e740a19624526203b6351d0a3a94fa329c145786e679e7b82c71a38628ac8"),
    );
    assert!(key.verify_sha384(b"sample", &sig));
    assert!(ferrum_crypto::verify_signature(&spki, 0x0503, b"sample", &sig));
    assert!(!key.verify_sha384(b"tampered", &sig));
}

// ---------- RSASSA-PKCS1-v1_5: RFC 7515 Appendix A.2 ----------

#[test]
fn rsa_pkcs1v15_sha256_rfc7515() {
    let n = h("a1f8160ae2e3c9b465ce8d2d656263362b927dbe29e1f02477fc1625cc90a136e38bd93497c5b6ea63dd7711e67c7429f956b0fb8a8f089adc4b69893cc1333f53edd019b87784252fec914fe4857769594bea4280d32c0f55bf62944f130396bc6e9bdf6ebdd2bda3678eeca0c668f701b38dbffb38c8342ce2fe6d27fade4a5a4874979dd4b9cf9adec4c75b05852c2c0f5ef8a5c1750392f944e8ed64c110c6b647609aa4783aeb9c6c9ad755313050638b83665c6f6f7a82a396702a1f641b82d3ebf2392219491fb686872c5716f50af8358d9a8b9d17c340728f7f87d89a18d8fcab67ad84590c2ecf759339363c07034d6f606f9e21e05456cae5e9a1");
    let e = h("010001");
    let rsa_pub = der(0x30, &[der_int(&n), der_int(&e)].concat());
    let alg = der(0x30, &[der(0x06, &h("2a864886f70d010101")), der(0x05, &[])].concat());
    let spki = der(0x30, &[alg, der(0x03, &[vec![0], rsa_pub].concat())].concat());

    let msg = b"eyJhbGciOiJSUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ";
    let sig = h("702e218943e88fd11eb5d82dbf7845f34106ae1b81fff7731116add1717d83656d420afd3c96eedd73a2663e5166687b000b87226e0187ed1073f945e582adfcef16d85a798ee8c66ddb3db8975b17d09402beedd5d9d97007108db28160d5f8040ca7445762b81fbe7ff9d92e0ae76f24f25b33bbe6f44ae61eb1040acb20044d3ef9128ed40130795bd4bd3b41eecad066ab651981fde48df77f372dc38b9fafdd3befb18b5da3cc3c2eb02f9e3a41d612caad15911273a05f23b9e838faaf849d698429ef5a1e88798236c3d40e604522a544c8f27a7a2db80663d16cf7caea56de405cb2215a45b2c25566b55ac1a748a070dfc8a32a469543d019eefb47");

    let key = ferrum_crypto::rsa::RsaPublicKey::from_spki(&spki).unwrap();
    assert_eq!(key.bits, 2048);
    assert!(key.verify_pkcs1v15_sha256(msg, &sig));
    assert!(ferrum_crypto::verify_signature(&spki, 0x0401, msg, &sig));
    assert!(!key.verify_pkcs1v15_sha256(b"tampered", &sig));
}
