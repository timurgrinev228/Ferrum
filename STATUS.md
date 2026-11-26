# Status and known limitations

Ferrum is an experimental, from-scratch browser engine. All layers are
implemented in this repository and all unit/integration tests pass.

## Working

- `cargo test --workspace` — all crates green.
- Headless rendering of local HTTP pages with inline CSS and JavaScript:
  `cargo run -p ferrum -- --headless --screenshot out.png http://localhost/`
- DOM dumping, link click handling, URL bar, basic windowed shell.
- TLS 1.3 handshake against public sites: ClientHello, X25519 key share,
  encrypted handshake messages, CertificateVerify and certificate chain
  validation with system roots.
- AES-GCM, ChaCha20-Poly1305, X25519, RSA-PSS/PKCS#1, ECDSA P-256, SHA-2,
  HKDF/HMAC/PBKDF2, DER and X.509 parsing are verified against standard vectors.

## Known limitations

- TLS 1.3 application-data records after the handshake are not yet decrypted
  successfully by the client, so HTTPS page bodies may be empty. The handshake
  against a local server (https://0.0.0.0/) now completes end to end, including
  RSA-PSS CertificateVerify verification and multiple handshake records.
  Debugging the application traffic-secret derivation is the next task.
- JPEG, GIF, WebP, video and HTTP/2 are not implemented.
- CSS supports a practical subset: no grid, flexbox layout engine, transforms,
  or full selector syntax.
- JavaScript is a tree-walking interpreter with a subset of ES5/ES6: no
  regular expressions, modules, generators, or full prototype chain.
- The GUI shell has no history stack, tabs, or back/forward buttons wired yet.

## Next steps

1. Fix TLS 1.3 application traffic secrets (compare against RFC 8446 test
   vectors and an independent implementation).
2. Add JPEG baseline decoder and simple audio output.
3. Expand CSS selector and layout coverage.
