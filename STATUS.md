# Status and known limitations

Ferrum is an experimental from-scratch browser engine (Rust, Apache-2.0). The end-to-end path URL → TCP/TLS → HTTP/1.1 → HTML → CSS → JS → layout → RGBA raster works in headless and windowed modes. Full capability list: `docs/SUPPORT.md`.

## Verified numbers (release build)

| Case | Result |
|---|---|
| `https://example.com`, `--headless --screenshot` | ~1.5 s |
| Wikipedia article (`/wiki/RSS`) | ~5.4 s |
| Wikipedia peak RSS, `FERRUM_CJK` unset | ~136 MB (was ~600 MB before lazy fonts / image size guards) |

Timings are network-dependent; measured on this workstation.

## Supported

- HTTP/1.1 keep-alive pool, redirects, cookies, chunked, gzip/deflate.
- Own TLS 1.3: X25519, AES-GCM / ChaCha20-Poly1305, RSA-PSS/PKCS#1, ECDSA P-256, X.509 with system roots.
- HTML/DOM, CSS subset (selectors, cascade, flexbox, basic grid, variables, @media, animations, SVG subset), JS subset (classes/extends, closures, generators, destructuring, template literals, DOM events).
- Own regex engine backing `RegExp` and string `match/search/replace/replaceAll/split` (flags `i g m s`, groups, backreferences, memoized backtracking).
- Canvas 2D painting: paths, arcs, fills, styles and text render into the page at the element's position.
- Own PNG/BMP/JPEG/GIF/WebP decoders and WAV PCM; MP3/OGG/video via ffmpeg. TTF via `fontdue`, Cyrillic included.
- Headless screenshot, `--dump-dom`, `--dump-text`, GUI shell with tabs, address bar, history, bookmarks and in-page find (Ctrl+F).

## Unsupported

- HTTP/2, WebGL, canvas `drawImage`, full SVG, full CSS Grid and selector syntax.
- JS modules; regex lookaround assertions.

## TLS fallback

The in-house TLS 1.3 handshake completes and validates certificates; application-data secrets are still being finished. On a failed secure request the HTTP client falls back to `curl -sS -L --compressed` (with `-k` under `--insecure`). Set `FERRUM_NO_CURL=1` to force the own stack and disable the fallback.

## CJK

CJK faces (~19 MB collections) are opt-in: `FERRUM_CJK=1`. Off by default; rare CJK glyphs use a compact bitmap fallback. Loading the collection costs hundreds of MB of RSS, which is why the default stays off.

## Test state

`cargo test --workspace` passes (520+ tests, warning-free build) and `bash scripts/smoke.sh` covers a local DOM/CSS/JS render plus an HTTPS leg.
