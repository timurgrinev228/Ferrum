# Ferrum

Experimental browser engine written from scratch in Rust. Full path implemented
in-tree: URL → TCP/TLS → HTTP/1.1 → HTML → CSS → JS → layout → RGBA raster → window.

No Blink/Gecko/WebKit/Servo crates. No TLS or crypto libraries: TLS 1.3 and all
primitives (SHA-2, AES-GCM, ChaCha20-Poly1305, X25519, bigint, RSA, ECDSA
P-256/P-384, DER, X.509) live in this workspace. External dependencies are limited
to windowing (`winit`, `softbuffer`) and font outlines (`fontdue`).
Licensed under Apache-2.0 (see `LICENSE`).

## Build and run

Rust edition 2024, resolver 3. Release profile: `opt-level = 3`, thin LTO, stripped.

```bash
cargo build --release
cargo test --workspace
./target/release/ferrum --headless --screenshot out.png https://example.com
./target/release/ferrum https://example.com
bash scripts/smoke.sh          # build + local HTTP + HTTPS screenshot check
```

`ffmpeg` is required for MP3/audio and video; system TTF fonts are used for text.
GUI prefers native Wayland; `FERRUM_X11=1` forces the X11 backend.

## Flags

| Flag | Effect |
|---|---|
| `--headless` | render without a window, print title/url/box/text stats |
| `--screenshot PATH` | write a PNG (implies rasterisation) |
| `--dump-dom` | print serialized DOM |
| `--dump-text` | print laid-out text runs |
| `--insecure` | skip TLS certificate verification |
| `--width N`, `--height N` | viewport size (default 1024×768) |
| `--help` | usage text |

Environment: `FERRUM_NO_CURL=1` disables the HTTPS `curl` fallback;
`FERRUM_X11=1` removes `WAYLAND_DISPLAY`. Default URL is `ferrum://home`;
`about:blank` and `data:` image URIs are built in. GUI keys: Ctrl+L address,
Ctrl+R reload, Alt+←/→ history, Ctrl+F in-page find (Enter/Shift+Enter steps
matches, Esc closes), Ctrl+T/Ctrl+W tabs.

## Crates

| Crate | Responsibility |
|---|---|
| `ferrum-url` | URL parser, resolution, percent encoding, origins |
| `ferrum-compress` | DEFLATE inflate, gzip, zlib, CRC32, Adler32 |
| `ferrum-crypto` | hashes, AEAD, KDF, X25519, RSA, ECDSA, DER, X.509 |
| `ferrum-tls` | TLS 1.3 handshake, records, PSK resumption, app data |
| `ferrum-http` | HTTP/1.1 client, redirects, cookies, chunked, encodings |
| `ferrum-html` | tokenizer, tree builder, DOM arena, selectors, serialization |
| `ferrum-css` | tokenizer, parser, cascade, computed style |
| `ferrum-js` | lexer, parser, tree-walking interpreter, DOM bindings |
| `ferrum-layout` | box model, inline/flex/grid layout, wrapping, SVG geometry |
| `ferrum-image` | PNG/BMP/JPEG/GIF codecs, RGBA buffer, PNG encoder |
| `ferrum-render` | software rasteriser, TTF glyph cache, UI chrome |
| `ferrum-codec` | WAV parser, ffmpeg audio/video fallback, media dispatch |
| `ferrum` | browser binary: headless renderer and winit/softbuffer shell |

Dependency flow: leaf crates (`url`, `compress`, `crypto`, `html`) → `tls`/`http` /
`css`/`image` → `js`/`layout`/`render`/`codec` → `ferrum` binary.

## Current limitations

- HTTP/1.1 only; no HTTP/2. Own TLS 1.3 handles handshake, app data and session
  tickets, but a `curl` fallback still runs on HTTPS errors unless disabled.
- Images: PNG (encode/decode), BMP, baseline sequential JPEG and GIF are native.
  WebP is not implemented. WAV PCM is native; other audio and video go through
  `ffmpeg`, and video shows only the extracted first frame. No audio output.
- CSS and layout cover a subset: flex and grid work partially, selectors skip
  advanced pseudo-classes; no full spec compliance, transforms/filters are not
  rendered.
- JS is an interpreter: classes, generators, templates and spread are parsed.
  A built-in regex engine backs `RegExp` and string `match/search/replace/
  split` (flags `i g m s`; no lookaround, no modules). Canvas 2D paths, arcs,
  fills and text are painted into the page; no WebGL or `drawImage`.
- GUI shell: tabs, address bar with autocomplete, history, bookmarks, dark
  chrome and in-page find (Ctrl+F). No downloads panel or extensions.
- Hard caps in the shell: DOM truncated at 1200 nodes, images over 2 MB skipped,
  bounded ffmpeg/WAV buffers and image dimensions.
- Active development: individual crates may be temporarily uncompilable between
  changes. Run `cargo test --workspace` before trusting a checkout.
