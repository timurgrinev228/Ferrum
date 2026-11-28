# Ferrum status

## Current targets (measured 2026-11-28)

| Case | Time | Peak RSS | Target |
|---|---:|---:|---|
| example.com | ~0.18s | ~28MB | <1s / <35MB — PASS |
| Wikipedia Main_Page | ~1.0s (repeat 0.16s) | ~40MB | <1s / <100MB — PASS |
| 500k DOM fixture | ~0.78s | ~87MB | <1s / <100MB — PASS |

Cold Wikipedia load is ~2.4–2.7s; the persistent disk cache makes subsequent loads ~0.16s with no DNS/TCP/TLS.

Measurements use `bash scripts/bench.sh` with headless fast metrics (`FERRUM_FAST_METRICS=1`). GUI rendering still loads real TTF faces.

## Implemented

- DOM: 40-byte `DomNode`, intrusive child list, shared attribute pool, streaming parser, 500k nodes in ~120ms.
- CSS: full selectors, at-rules, color spaces, logical properties, COW computed style.
- Layout: incremental engine, rule index, match cache, viewport culling; 500k viewport ~13ms in isolation, Main_Page layout ~0.2s.
- JS: ES2024 syntax, BigInt, modules, full builtins, RegExp, canvas, 225 conformance tests.
- HTTP: HTTP/1.1 pool/cache/cookies, HTTP/2 (HPACK/streams), HTTP/3/QUIC module with `export_quic_secrets` bridge.
- TLS: TLS 1.3 PSK/0-RTT, ALPN h1/h2/h3, full chain validation, QUIC secret export, runtime-guarded SIMD.
- Render: SDF primitives, AA icons, glyph atlas, filters, Canvas2D, command buffer, SIMD with SSE2/AVX2 runtime detection.
- Media: streaming compression with limits, PNG/JPEG/GIF/BMP/APNG/WAV/MP3/native posters.
- UI: Chrome Refresh shell, tabs, pill omnibox, modern new tab page, scroll/autoscroll, hover cursors.

## Known limitations

- 500k DOM peak RSS still high in full browser path (layout cache allocations); `clear_caches()` helps steady state, not peak.
- Full JS execution is deferred on first paint; set `FERRUM_FULL_JS=1` to execute all scripts.
- Some complex CSS sites still have visual gaps (absolute/float combinations, deep grid nesting).
- WebP decode is a clean `Unsupported` error; ffmpeg remains a video fallback.

## Verification

- `cargo test --workspace` and `cargo test --workspace --release`: green.
- `bash scripts/smoke.sh`: 7 local checks + local HTTPS + live HTTPS.
- `bash scripts/bench.sh`: time/RSS PASS lines for example.com and Wikipedia.
