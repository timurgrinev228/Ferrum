# Ferrum

A browser engine written from zero in Rust. Every layer is implemented in this
repository: URL handling, compression, cryptography and TLS, HTTP, HTML, CSS,
JavaScript, layout, rasterisation, image codecs and the browser shell itself.

> Status: active development. The engine is a research/experimental project,
> not a drop-in replacement for a production browser.

## Design goals

- **No browser engine dependencies.** No Blink/Gecko/WebKit, no servo crates.
- **No crypto dependencies.** SHA-256, AES-GCM, ChaCha20-Poly1305, X25519,
  bigint, RSA, ECDSA P-256, DER and X.509 live in `ferrum-crypto`.
- **Open source, Apache-2.0.** Every line is inspectable.
- **Working end-to-end path:** URL → TCP/TLS → HTTP → HTML → CSS → JS → layout → pixels.

## Workspace

| Crate | Responsibility |
|---|---|
| `ferrum-url` | URL parser, resolver, percent encoding, origins |
| `ferrum-compress` | DEFLATE inflate, gzip, zlib, CRC32, Adler32 |
| `ferrum-crypto` | hashes, AEAD, key exchange, signatures, X.509 |
| `ferrum-tls` | TLS 1.3 record layer and handshake |
| `ferrum-http` | HTTP/1.1 client, chunked transfer, redirects, cookies |
| `ferrum-html` | tokenizer, tree builder, DOM arena, serialization |
| `ferrum-css` | tokenizer, parser, selectors, cascade, computed style |
| `ferrum-js` | lexer, parser, interpreter, DOM bindings |
| `ferrum-layout` | box model, inline layout, line wrapping |
| `ferrum-image` | PNG/BMP codecs, software image buffers |
| `ferrum-render` | rasteriser, bitmap font, UI chrome |
| `ferrum-codec` | audio/image codec dispatch |
| `ferrum` | browser binary and window integration |

## Build and run

```bash
cargo build --release
cargo test --workspace
cargo run -p ferrum -- --headless --screenshot out.png https://example.com
cargo run -p ferrum -- https://example.com
```

## Status

- [x] Workspace and module boundaries
- [x] URL parser with relative resolution
- [x] DEFLATE/gzip/zlib
- [x] Crypto primitives, ECDSA/RSA, X.509 path validation
- [x] TLS 1.3 record layer, X25519 key exchange, encrypted handshake,
      CertificateVerify verification (handshake completes against public sites)
- [ ] TLS 1.3 application-data transfer (record keys need further debugging)
- [x] HTTP/1.1 client with redirects, cookies, chunked and content encodings
- [x] HTML tokenizer, tree builder and DOM
- [x] CSS parser, selectors and cascade
- [x] JavaScript lexer, parser, interpreter and DOM bindings
- [x] PNG/BMP and WAV codecs
- [x] Block/inline layout and software rasteriser
- [x] Headless rendering, screenshots and GUI shell

See `STATUS.md` for known limitations.
