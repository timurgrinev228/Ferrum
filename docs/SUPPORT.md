# Матрица поддержки Ferrum (0.1)

Сверено с исходниками `crates/*/src` (не со старыми `README.md`/`STATUS.md`). Обозначения: `+` работает, `~` частично, `—` нет.

## Протоколы и сеть

| Что | Статус | Факт из кода |
|---|---|---|
| HTTP/1.1 | + | `ferrum-http`: keep-alive пул, redirect'ы, cookie jar, chunked, gzip/deflate |
| HTTPS / TLS 1.3 | + | свой стек: X25519, AES-128-GCM, ChaCha20-Poly1305, X.509 + системные корни, ECDSA P-256/P-384, RSA PKCS#1 v1.5/PSS |
| curl fallback | ~ | включён при ошибке HTTPS; отключается `FERRUM_NO_CURL=1` (пока не доделаны application traffic secrets) |
| `http`, `https` | + | загрузка страниц и подресурсов |
| `ws`, `wss` | ~ | парсятся и допустимы в redirect; WebSocket-фрейминга нет, `ws` идёт как обычный TCP/HTTP |
| `about:blank`, `ferrum://` | + | встроенные страницы |
| `data:` | ~ | только base64-изображения в `<img src>` |
| `file:`, `ftp:` | ~ | только парсер URL, загрузки нет |
| HTTP/2, WebSocket API | — | — |

## HTML / DOM

| Что | Статус | Факт из кода |
|---|---|---|
| Токенайзер/tree builder | + | doctype, комментарии, void-элементы, raw text script/style, неявные html/head/body, entity decoding, `<template>` как fragment |
| Восстановление разметки | ~ | автозакрытие `p`/`li`/`td`/`option`, повторное открытие inline-тегов; нет foster parenting в таблицах |
| Селекторы DOM | + | tag/`*`, `.class`, `#id`, атрибуты (`= ~= \|= ^= $= *=`), `:first-child`, `:last-child`, `:nth-child()`, `:not()`, of-type, `:empty`, `:root` |
| Обход/мутация DOM | + | `children`, `parent/next/previousElementSibling`, `insertBefore`, `replaceChild`, `cloneNode`, `closest`, `matches`, `dataset`, `innerHTML`, `textContent` |
| События и observe | + | capture + bubble, `stopPropagation`, `preventDefault`, `MutationObserver`, `ResizeObserver`, `getComputedStyle`, `matchMedia` |

## CSS

| Что | Статус | Факт из кода |
|---|---|---|
| Селекторы | ~ | tag/class/id/атрибуты, потомки, `>`, `+`, списки, `:has()`, advanced-псевдоклассы; `:is()`/`:where()` надёжно не сопоставляются |
| Каскад | + | специфичность, `@layer`, `!important`, inline style, наследование, CSS-переменные `var()` |
| At-правила | + | `@media` (ширина), `@supports`, `@container` (ширина), `@keyframes`/`@-webkit-keyframes`, `@layer`, `@property`, вложенность `&` |
| Значения | + | px/em/rem/%/vw/vh/pt, `calc/min/max/clamp/round/mod/rem`, rgb/color-mix, градиенты |
| Свойства | ~ | display, size, margin/padding/border/radius, color/background, font, text, line-height, opacity, overflow, position, flex/grid, shadow, object-fit и др.; не полный спецификационный набор |
| Раскладка | ~ | block/inline, flex (wrap/gap/align), grid (areas/subgrid/place-items), таблицы, float, relative/absolute/fixed/sticky, columns, clip-path/mask, animations/transitions, view transitions |
| Нет | — | WebGL, полный CSS Grid/SVG, полноценные псевдоклассы состояния (`:hover` и т.п.) |

## JavaScript

| Что | Статус | Факт из кода |
|---|---|---|
| Синтаксис | + | `var/let/const`, деструктурирование, spread/rest, функции/стрелки/замыкания, `class`/`extends`/`super`, генераторы/`yield`, шаблонные строки, optional chaining, `??`/`??=`/`||=`/`&&=`, `for`/`for..in`/`for..of`/`while`/`do`/`switch`/`try/catch/finally`/`throw` |
| `async`/`await` | ~ | парсится, выполняется синхронно как Promise (реальный event loop отсутствует) |
| Встроенные | + | console, Math, JSON, Object, Array, String, Number, Boolean, Map/Set/WeakMap/WeakSet, Symbol, Intl.NumberFormat, Reflect, Proxy, Promise, setTimeout/setInterval, queueMicrotask, rAF/cancelAF, URL/URLSearchParams, TextEncoder/Decoder, Blob, Event/EventTarget, AbortController, fetch |
| DOM bindings | + | window/document/location/navigator, localStorage/sessionStorage, querySelector(All), обход/мутация, style/classList/dataset, события, observers |
| Canvas 2D | + | `getContext('2d')`: `fillRect`, `strokeRect`, `clearRect`, `beginPath/closePath/moveTo/lineTo`, `arc`, `fill`, `stroke`, `fillText`, `strokeText`, `save/restore`, свойства `fillStyle`/`strokeStyle`/`lineWidth`/`font`; команды рисуются в поверхность и компонуются на позиции элемента |
| RegExp | + | собственный движок (`crates/ferrum-js/src/regex.rs`): литералы и `new RegExp`, флаги `i g m s`, группы, backreference'ы, классы, ленивые/жадные квантификаторы, защита от катастрофического бэктрекинга; `exec/test/lastIndex`, строковые `match/search/replace/replaceAll/split` |
| Нет | — | модули `import/export`, `Date`, lookaround- assertions в regex, полная цепочка прототипов |

## Медиа и рендер

| Что | Статус | Факт из кода |
|---|---|---|
| PNG | + | свой decoder/encoder, все 5 фильтров, альфа/палитра/tRNS |
| BMP | + | 8/24/32 bit, top-down/bottom-up |
| JPEG | + | свой baseline sequential (JFIF, Huffman); progressive не поддерживается |
| GIF | + | свой decoder: LZW, палитры, interlace, disposal |
| WebP | — | `decode_webp` — заглушка, возвращает Unsupported |
| Аудио | ~ | WAV PCM свой; MP3/OGG и др. декодируются через ffmpeg; воспроизведения звука нет |
| Видео | ~ | ffmpeg вытаскивает до 8 кадров, fallback на `poster`; таймлайн/звук отсутствуют |
| SVG | ~ | rect/circle/ellipse/line/polyline/polygon/path/text/image/use, градиенты, transform/filter/mask/pattern |
| Растеризатор/шрифты | + | свой RGBA: прямоугольники, границы, alpha, скругления, тени; TTF через `fontdue`, кириллица, кэш глифов, метрики |
| Поиск по странице | + | Ctrl+F открывает панель: счётчик совпадений `n/m`, Enter/Shift+Enter — вперёд/назад, Esc — закрыть; активное совпадение подсвечивается, страница прокручивается к нему |
| Ограничение | — | ошибки JS не останавливают загрузку: рендерится то, что разобралось; DOM на страницах >1200 узлов обрезается |
