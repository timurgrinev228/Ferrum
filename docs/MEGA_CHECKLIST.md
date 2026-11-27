# Ferrum mega-checklist

Цель: самописный стек, 500 000 DOM-нод без обрезки, HTTP/1.1 + HTTP/2 + HTTP/3, полный CSS и JS, минимальные CPU/RAM.

Главный KPI paneer: **открытие страницы < 1s** (Chrome ~2.5s). Каждый слой должен укладываться в бюджет:
- DNS+TCP+TLS: < 80ms (TLS 1.3 resumption/0-RTT, PSK);
- HTTP: < 120ms (h2/h3 multiplexing, keep-alive, compress);
- HTML parse: < 80ms (streaming, arena);
- CSS+layout: < 200ms (incremental, viewport culling, style cache);
- JS: < 150ms (lazy compile, only visible scripts);
- first paint: < 100ms (async images after first paint);
- итого < 1s на example.com/Wikipedia portal.

Принципы:
- никаких `truncate(1200)` / `.take(4)` / HiddenDOM;
-OM,
- каждый этап имеет бенчмарк и тест;
- agent работает только в своей зоне, коммиты/push делает paneer.

## A. DOM 500 000 nodes — `ferrum-html`
- [ ] Streaming tokenizer: не строить весь `Vec<Node>` для больших документов без нужды.
- [ ] Compact arena: `Vec<Node>` с `u32` индексами. **Запрещены `SmallVec` и любые per-node аллокации.** Интрузивный_double-linked список детей прямо в ноде: `first_child, last_child, next_sibling, prev_sibling: u32`. Атрибуты — единый пул `Vec<Attr>` со смещениями `attr_start: u32, attr_len: u16` в ноде. Целевой размер `Node` 32–40 байт (500k × 36B ≈ 18MB). Без внешнего крейта smallvec.
- [ ] `ids: HashMap<String, NodeId>` — только для реальных `id`, без копий строк.
- [ ] Инкрементальный парсер: `append_chunk`, `finish`, event-based callbacks.
- [ ] Selector index: class/id/tag → `Vec<NodeId>` для быстрых `querySelectorAll`.
- [ ] `cloneNode`, `importNode`, `DocumentFragment`, template content без depth recursion blowup.
- [ ] Entity decoding без аллокаций на каждом `&amp;`.
- [ ] Тест: 500 000 `<div>` узлов, parse < 2s release, **RSS < 100MB / Peak Heap < 96MB**. Не 512MB — 420MB не принимается.

## B. CSS foundation — `ferrum-css`
- [ ] Полный набор селекторов: `:is/:where/:not/:has/:nth-*`, `::before/::after`, all attribute ops.
- [ ] Каскад: `@layer`, `!important`, origin, scope, containment.
- [ ] Все at-rules: `@media`, `@container`, `@supports`, `@property`, `@keyframes`, `@font-face`.
- [ ] Values: `calc/min/max/clamp`, `var()`, color-spaces, `env()`, `attr()`.
- [ ] Logical properties, `writing-mode`, `direction`, `unicode-bidi`.
- [ ] Intermediate representation for computed style with copy-on-write.
- [ ] Тест: 100 000 правил, match на 100 000 узлах < 1s release, RSS < 100MB.

## C. Layout 500k — `ferrum-layout`
- [ ] Incremental layout: грязные поддеревья только после мутации.
- [ ] Style cache keyed by (node, parent fingerprint, viewport).
- [ ] Viewport culling до создания box/runs для offscreen.
- [ ] Block/inline/flex/grid/table/float/absolute/sticky без depth recursion stack overflow.
- [ ] Fragmentation, columns, ruby, math, `content-visibility`.
- [ ] Text measurement cache, shaping cache, bidirectional text.
- [ ] Тест: 500k узлов, layout видимого viewport < 100ms release.

## D. Render — `ferrum-render`
- [ ] SDF rounded rects/circles, AA icons (done stage UI, keep).
- [ ] Glyph atlas with LRU, subpixel LCD, fallback chain CJK/Arabic/emoji.
- [ ] GPU-ready command buffer (even if software raster now).
- [ ] Filter stack: blur, drop-shadow, backdrop-filter, mix-blend-mode.
- [ ] Canvas 2D rasterization from recorded commands.
- [ ] Любые `std::arch::x86_64` интринсики только с runtime-детектом (SSE2 baseline / AVX2 optional + scalar fallback), иначе SIGILL на старом CPU.
- [ ] Тест: 4K frame, 10k glyphs, 100 images — 60 FPS budget.

## E. JS engine — `ferrum-js`
- [ ] Lexer/parser: ES2024+, modules, regex literals, bigint, private fields, decorators basics.
- [ ] Runtime: classes, generators, async/await, promises microtask queue, iterators, Symbol.
- [ ] Builtins: full Array/String/Object/Number/Math/Date/RegExp/Map/Set/WeakMap/WeakSet/ArrayBuffer/TypedArrays.
- [ ] Web APIs: DOM, events capture/bubble, fetch, storage, workers, WebSocket, canvas, observers.
- [ ] Intl full, URL, URLSearchParams, TextEncoder/Decoder, AbortController, Proxy/Reflect.
- [ ] Module loader with import/export, dynamic import, no external deps.
- [ ] Tests: 200+ conformance cases.

## F. HTTP/1.1 — `ferrum-http`
- [ ] Keep-alive pool, pipelining, retry on stale connection.
- [ ] Chunked, trailers, gzip/deflate/br/zstd, range, conditional requests.
- [ ] Cookie jar: domain/path/secure/SameSite/Expires.
- [ ] Redirects, HSTS, cache validators, proxy support.
- [ ] Tests: loopback server matrix.

## G. HTTP/2 — `ferrum-http/src/h2.rs`
- [ ] Connection preface, SETTINGS, HEADERS, DATA, WINDOW_UPDATE, PING, GOAWAY, RST_STREAM.
- [ ] HPACK static+dynamic table, Huffman decode.
- [ ] Multiplexed streams, priorities, flow control, server push.
- [ ] ALPN `h2` through `ferrum-tls`.
- [ ] Tests: recorded frames + loopback synthetic server.

## H. HTTP/3 / QUIC — `ferrum-http/src/h3.rs`
- [ ] UDP socket, QUIC packet header, long/short header, PN encryption.
- [ ] TLS 1.3 handshake over QUIC, ALPN `h3`.
- [ ] Streams (bidirectional/unidirectional), flow control, retransmission.
- [ ] QPACK, HEADERS/DATA frames, GOAWAY.
- [ ] Congestion control (Reno/Cubic baseline), 0-RTT resumption.
- [ ] ГРАНИЦА: агент I единолично владеет `ferrum-tls` и публикует `export_quic_secrets`; агент H только вызывает этот API из `h3.rs`, не редактирует `ferrum-tls`.
- [ ] Tests: synthetic QUIC frames + recorded traces.

## I. Crypto/TLS — `ferrum-tls`, `ferrum-crypto`
- [ ] TLS 1.3 full: PSK resumption, 0-RTT, key update, post-handshake auth.
- [ ] ALPN negotiation for h1/h2/h3.
- [ ] X.509: full chain, CRL/OCSP stub, name constraints, EKU, pinning.
- [ ] Constant-time bigint/ECC. SIMD только с runtime-проверкой `is_x86_feature_detected!("avx2")` и обязательным SSE2/скалярным фоллбэком; никаких безусловных `std::arch::x86_64` интринсиков (иначе SIGILL на i686/старом x86).
- [ ] Публичный `export_quic_secrets`: Initial/Handshake/1-RTT keys + HKDF-Expand-Label с префиксом `quic ` для агента H. Агент I владеет `ferrum-tls` единолично.
- [ ] Tests: RFC vectors + live handshake.

## J. Compression/media
- [ ] `ferrum-compress`: gzip/deflate/br/zstd, streaming, no OOM on bombs.
- [ ] `ferrum-image`: PNG/JPEG/GIF/BMP/WebP, animated, ICC, EXIF orientation.
- [ ] `ferrum-codec`: WAV/MP3/Opus/AV1/H.264 posters, no ffmpeg fallback eventually.
- [ ] Tests: corpora + fuzz.

## K. GUI shell — `crates/ferrum/src/main.rs`
- [ ] True tab list, back/forward history per tab, scroll position per tab.
- [ ] Omnibox, bookmarks, menu, autocomplete, shortcuts.
- [ ] Mouse wheel, keyboard scroll, middle-click autoscroll/new background tab.
- [ ] Resize relayout, viewport culling, raster reuse, hover cursors.
- [ ] Memory: release transient fonts after paint, trim allocator.
- [ ] Test: GUI smoke under Xvfb, screenshot diff.

## L. Verification
- [ ] `cargo test --workspace` and `--release` green.
- [ ] `scripts/bench.sh` замеряет `/usr/bin/time -v` (Maximum resident set size): example.com **< 35MB**, 500k DOM **< 100MB**, Wikipedia < 100MB на вкладку.
- [ ] Orchestration: 3 волны; каждый агент использует свой `CARGO_TARGET_DIR=/tmp/target-agent-$ID`, чтобы не блокировать Cargo.lock. Волна 1: A(html), B(css), I(tls/crypto), J(compress/image). Волна 2: C(layout), E(js), F/G/H(http h1/h2/h3 в разных файлах). Волна 3: D(render), K(GUI), L(scripts).
- [ ] `scripts/smoke.sh` covers local + HTTPS + h2/h3 synthetic servers.
- [ ] Every agent reports zone, files changed, tests; paneer commits/pushes.
