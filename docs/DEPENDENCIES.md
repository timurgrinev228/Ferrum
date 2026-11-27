# Внешние зависимости Ferrum

Обследование: `cargo tree --workspace`, Linux/Wayland, Cargo.lock от 2026-11-27.
Все 13 крейтов в воркспейсе — собственные `ferrum-*`; они не внешние зависимости.

## Прямые внешние зависимости

Всего три. Остальные 90+ — их транзитивные хвосты.

| Крейт | Версия | Где объявлен | Использование | Поддеревьев (уников) |
|---|---|---|---|---|
| `winit` | 0.30.13 | `crates/ferrum/Cargo.toml` | окно, event loop, клавиатура/мышь, `WindowEvent` (`src/main.rs:511-843`) | 93 |
| `softbuffer` | 0.4.8 | `crates/ferrum/Cargo.toml` | software framebuffer: `resize`, `buffer_mut`, `present` (`src/main.rs:538-828`) | 56 |
| `fontdue` | 0.9.5 | `crates/ferrum-render/Cargo.toml` | TTF-парсинг, `rasterize[_subpixel]`, метрики, кэш глифов | 8 |

Уникальных внешних крейтов в дереве: **93**. Из них ~85 приходятся на пару `winit` + `softbuffer`.
`fontdue` тянет `hashbrown`, `ttf-parser`, `core_maths`/`libm`, `allocator-api2`, `equivalent`, `foldhash`.

Основной мусор в дереве: X11 (`x11rb`, `x11-dl`, `tiny-xlib`, `as-raw-xcb-connection`), KMS/DRM (`drm`, `drm-ffi`, `drm-sys`, `drm-fourcc`), Wayland CSD (`sctk-adwaita`, `tiny-skia`, `ab_glyph`, `wayland-csd-frame`), proc-macro (`syn` v2 и v3, `quote`, `bytemuck_derive`), `rustix` в трёх версиях, `linux-raw-sys` в трёх версиях.

## Что вырезать и чем заменить — по приоритету

### 1. Высокий: GUI за опциональным feature

`winit` и `softbuffer` нужны **только** внутри `run_gui()` в `crates/ferrum/src/main.rs`.
Headless-режим и `--screenshot` их не используют вообще.

- Сделать зависимости optional и добавить feature `gui = ["winit", "softbuffer"]`, по умолчанию headless.
- Вызовы `run_gui` и саму функцию обернуть в `#[cfg(feature = "gui")]` (правка `src` — вне зоны этой задачи).
- Эффект: при headless-сборке внешних зависимостей остаётся **8** (`fontdue` + её хвост) вместо 93.
- Замена для окна, если без winit: минимальный raw-бэкенд на `wayland-client` + `wayland-protocols` + `memmap2` (host machine: Linux/Wayland) либо `x11rb` для X11. Окно, ввод и shm-буфер придётся писать самому; движок уже умеет рисовать в RGBA-буфер, `softbuffer` нужен только для передачи буфера в окно.

### 2. Средний: урезать фичи, если GUI оставляем обязательным

В `crates/ferrum/Cargo.toml` (пока не трогаем):

```toml
winit = { version = "0.30", default-features = false, features = ["wayland", "rwh_06"] }
softbuffer = { version = "0.4", default-features = false, features = ["wayland"] }
```

Проверено на копии манифестов: **93 → 68** (−25 крейтов). Уходят весь X11 (`x11rb`, `x11-dl`, `tiny-xlib`, `as-raw-xcb-connection`, `gethostname`), KMS/DRM (`drm*`, `linux-raw-sys 0.9`), `sctk-adwaita` + `tiny-skia` + `ab_glyph`, `bytemuck`/`syn v3`.
Минус: теряется X11, KMS и системные рамки CSD — на CachyOS/KDE Wayland это нормально, но кроссплатформенность падает. Вариант с X11 (`features = ["x11", "rwh_06"]` / `["x11"]`) даёт похожий выигрыш ценой Wayland.

### 3. Низкий: `fontdue` трогать не стоит

Всего 8 крейтов, из них реальноneeded — TTF-парсер и растерайзер. Варианты замены:

- `ttf-parser` напрямую + собственный растерайзер глифов (у проекта уже есть RGBA-растерайзер в `ferrum-render`) — убирает `hashbrown` и `libm`, но теряет готовый subpixel-растеризатор и кэш.
- `ab_glyph` — легче по зависимостям, но добавляет `ab_glyph_rasterizer` + `owned_ttf_parser`, выигрыш минимален.
- оставить как есть: цена 8 крейтов, отдача — корректные метрики, кириллица, реальные переносы строк.

Итог: приоритет 1 даёт ~91% сокращения дерева, приоритет 2 — ~27% без правок `src`, приоритет 3 — cosmetic.

## Вне Cargo: внешние runtime-зависимости

Не показываются в `cargo tree`, но являются внешними:

- `curl` — fallback тела HTTPS-ответа, `crates/ferrum-http/src/lib.rs:268`; отключается `FERRUM_NO_CURL=1`. Вырезается только после починки application traffic secrets в `ferrum-tls`.
- `ffmpeg` — аудио/видео, `crates/ferrum-codec/src/lib.rs:185,205,262`. Замена — собственные декодеры MP3/OGG/видео (сейчас есть только WAV/PNG/BMP/JPEG/GIF).

Правки в `Cargo.toml`, `src` и `Cargo.lock` в этой задаче не производились; только этот файл.
