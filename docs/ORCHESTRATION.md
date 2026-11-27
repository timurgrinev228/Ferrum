# Agent orchestration — mega checklist

Правила:
- каждый агент работает только в своей зоне и НЕ делает commit/push;
- все cargo-команды агентов используют свой `CARGO_TARGET_DIR=/tmp/target-agent-$ID`;
- финальную сборку, тесты и коммит делает paneer;
- agent I единолично владеет `ferrum-tls` и публикует `export_quic_secrets`; agent H только вызывает этот API из `h3.rs`.

## Wave 1 — foundation
- A `ferrum-html`: 500k DOM, intrusive child list, attribute pool, RSS < 100MB.
- B `ferrum-css`: full selectors/at-rules/values, COW computed style.
- I `ferrum-tls` + `ferrum-crypto`: TLS 1.3 full, ALPN, `export_quic_secrets`, SSE2 fallback.
- J `ferrum-compress` + `ferrum-image` + `ferrum-codec`: streaming compression, media, fuzz corpora.

## Wave 2 — engines on top
- C `ferrum-layout`: incremental/500k/culling, RSS < 100MB.
- E `ferrum-js`: ES2024+, builtins, Web APIs, modules, 200+ conformance tests.
- F `ferrum-http/src/lib.rs`: full HTTP/1.1.
- G `ferrum-http/src/h2.rs`: HTTP/2 frames/HPACK/streams.
- H `ferrum-http/src/h3.rs`: QUIC/HTTP3, calls I's `export_quic_secrets`.

## Wave 3 — output and verification
- D `ferrum-render`: glyph atlas, filters, canvas raster, SSE2 fallback.
- K `crates/ferrum/src/main.rs`: GUI shell, tabs, scroll, resize, culling (paneer).
- L `scripts/bench.sh`, `scripts/smoke.sh`, `tests/fixtures/500k.html`: bench targets example.com < 35MB, 500k < 100MB, wiki < 100MB/tab.

## Integration order
1. Wait for each agent's completion notice.
2. `cargo test --workspace` and `cargo test --workspace --release`.
3. `cargo build --release -p ferrum`.
4. `bash scripts/smoke.sh`, `bash scripts/bench.sh`.
5. Single linear commit + push with full history preserved.
