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

## Roadmap

- [x] Workspace and module boundaries
- [x] URL parser with relative resolution
- [x] DEFLATE/gzip/zlib
- [x] Crypto primitives and certificate validation
- [ ] TLS 1.3 client
- [ ] HTTP client
- [ ] HTML parser and DOM
- [ ] CSS cascade
- [ ] JavaScript interpreter
- [ ] Layout and software renderer
- [ ] GUI browser shell
