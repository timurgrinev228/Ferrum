# COMPAT_AUDIT — JS/DOM/CSS vs популярные сайты

Срез кода 2026-11-27 ~13:20. Источник истины — код, не `SUPPORT.md`.
Базой сравнения взяты типичные/react-vue-next/GitHub/YouTube/рекламные и аналитические bundle'ы: `DOMContentLoaded`, `Promise/async`, `fetch/XHR`, `RegExp/Date`, observers, DOM-геометрия, CSSOM, dynamic pseudo-классы.

## Что реально есть

- **JS**: `var/let/const`, замыкания, стрелки, классы + `extends/super`, деструктуризация, spread/rest, optional chaining, `switch`, генераторы; `console/Math/JSON/Object/Array/String/Number`, `Map/Set/WeakMap/WeakSet`, `Proxy/Reflect`, `Symbol` (строка), typed arrays, `URL/URLSearchParams`, `Blob`, `AbortController`, `Event/CustomEvent`, `Intl.NumberFormat` (упрощённый).
- **DOM**: `getElementById`, `querySelector(All)`, `createElement/TextNode/DocumentFragment`, append/insert/replace/remove/clone, атрибуты + NS, `dataset`, `classList`, `style` (только kebab-case), события (capture/bubble/storage/mutation/resize), `getComputedStyle` (~20 св-в), canvas 2d (8 команд), XPath `document.evaluate`.
- **CSS**: селекторы tag/class/id/attr, комбинаторы, `:not/:is/:where/:has/:nth-*`, `@media/@supports/@container/@layer/@keyframes`, вложенность, CSS-переменные, `color-mix`, `calc/clamp/min/max`; в layout — flex/grid/transform/position/overflow/таблицы/псевдоэлементы через raw-декларации.

## Приоритеты

### P0 — блокирует выполнение почти любого современного сайта

1. **Живой event loop и жизненный цикл страницы.** Загружаются только первые 4 `<script>`; нет `defer/async/type=module/import/export`, `DOMContentLoaded`/`load`. `setTimeout` игнорирует задержку, `setInterval` — одноразовый, нет `clearTimeout/clearInterval`. `run_timers()` вызывается один раз за страницу; GUI не dispatching `click/input/change/submit/keydown`, инлайновые `onclick=...` не устанавливаются.
   - Реализация: `crates/ferrum/src/main.rs` — `load_page()` (~128–149), `link_at()` (468), `run_gui()` (~779–795); `crates/ferrum-js/src/interp.rs` — `install_globals()` timers (~187–198), `run_scripts()` (699), `run_timers()` (925), `make_event()` (776), `document_prop()` addEventListener (1885); `crates/ferrum-js/src/parser.rs` — модульный синтаксис.

2. **Настоящие Promise/async/сеть.** `Promise` — синхронный thenable: нет `catch/finally/allSettled/race`, `reject` ведёт себя как `resolve`. `await` парсится как unary и вычисляется в `undefined`; `async function` просто теряет `async`. `fetch` — синхронный GET без init/headers/body/signal, у ответа нет `headers/clone/arrayBuffer`. Нет `XMLHttpRequest`, `EventSource`, `WebSocket`.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `install_globals()` (~424–471), `Expr::Unary` в `eval_inner()` (~1409), `promise_of()` (~2866); `crates/ferrum-js/src/parser.rs` — `unary()` (~268), `statement()` (~54); `crates/ferrum-js/src/lib.rs` — тесты парсера.

3. **RegExp и Date.** Regex-литерал lexer превращает в непрозрачный `Str`; глобального `RegExp` нет, нет `String.match/matchAll`, `replace(/re/)`, `split(/re/)`. Глобала `Date` нет вообще (Date/UTM/кэш-бастинг, аналитика).
   - Реализация: `crates/ferrum-js/src/lexer.rs` — `regex_allowed()` (14), ветка regex (~108–130); `crates/ferrum-js/src/interp.rs` — `install_globals()` (135), `string_prop()` (2986).

### P1 — ломает major-функциональность и вёрстку

4. **DOM-геометрия и CSSOM.** Нет `getBoundingClientRect/getClientRects`, `offset*/client*/scroll*`, `focus/blur/scrollIntoView`, `style.cssText`, `style.setProperty/getPropertyValue`, `getComputedStyle().getPropertyValue()`. Имя `style.backgroundColor` пишется в inline style как есть и не превращается в `background-color` — layout его не видит. `getComputedStyle` не отдаёт grid/flex/transform.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `dom_prop()` (1953), `set_dom_prop()` (2211), `style_prop()` (2232), `computed_style_object()` (733); `crates/ferrum-css/src/lib.rs` — `apply()` (927); `crates/ferrum-layout/src/lib.rs` — `declared_string()` (1833).

5. **Живые состояния форм/элементов.** `input.value`/read и `checked` читают атрибуты, а не текущее состояние; GUI меняет атрибут `value`, но не шлёт `input/change`. `dataset` — снимок на момент чтения. `classList.add/remove` возвращают инвертированные bool вместо `undefined`. Нет `FormData`, `Element.checkValidity`.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `dom_prop()` (1953–1963, 2184), `set_dom_prop()` (2211–2229), `classlist_prop()` (2237), `install_globals()`; `crates/ferrum/src/main.rs` — ввод в `run_gui()` (~664–705).

6. **Observers/адаптивность.** `MutationObserver` есть, но без `attributeFilter/attributeOldValue/characterDataOldValue`. `ResizeObserver` считает размер из computed style/атрибутов, а не из реального layout box. Нет `IntersectionObserver` (lazy-load, infinite scroll). `matchMedia` — снимок с захардкоженной шириной 1024 и без `addEventListener('change')`.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `install_globals()` (~476–584), `deliver_resizes()` (895), `mutation_records_for()` (~894); `crates/ferrum-layout/src/lib.rs` — box tree/`Layout`.

7. **Динамический CSS и CSSOM.** Неизвестные псевдоклассы (`:hover`, `:focus`, `:focus-visible`, `:placeholder-shown`, `:target`, …) в `pseudo_matches` и `match_simple` возвращают `true` — правила применяются всегда; реального hover/focus_state нет. Нет `document.styleSheets`, `CSSStyleSheet.insertRule`, `CSS.supports`. Нет `@font-face`/webfonts (иконные шрифты и Google Fonts не грузятся).
   - Реализация: `crates/ferrum-css/src/lib.rs` — `pseudo_matches()` (634), `match_compound()` (~721), `parse_scope()` (280); `crates/ferrum-html/src/lib.rs` — `match_simple()` (312, ветка `_ => true`); `crates/ferrum-js/src/interp.rs` — `document_prop()` (1885); `crates/ferrum-render/src/lib.rs` — `FontSet` (101); `crates/ferrum/src/main.rs` — загрузка CSS в `load_page()`.

8. **Окружение браузера.** Нет `history.pushState/replaceState`, `popstate/hashchange`, `navigator.sendBeacon/clipboard/permissions`, `crypto.subtle/randomUUID`, `structuredClone`, `URL.createObjectURL`, `File/FileReader`, `Worker/ServiceWorker`, `EventSource`. `localStorage/sessionStorage` — в памяти и не шарятся с http-клиентом; cookie без path/domain/secure/expiry.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `install_globals()` (135), `location_prop()` (1870), `document_prop()` (1885), storage-замыкание (~598–690); `crates/ferrum-http/src/lib.rs` — cookie jar; `crates/ferrum/src/main.rs` — синхронизация cookies (148).

### P2 — обходимые, но заметные на сложных страницах

9. **Canvas/WebGL.** 2d-context: только `fillRect/clearRect/strokeRect/beginPath/moveTo/lineTo/stroke/fillText`; нет `drawImage`, `arc`, кривых, `measureText`, `globalAlpha`, градиентов, `ImageData`. WebGL отсутствует — графики, редакторы, игры не работают.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `dom_prop()` getContext (~2155); `crates/ferrum-render/src/lib.rs` — `CanvasCommand` и отрисовка; `crates/ferrum/src/main.rs` — потребление команд canvas.

10. **Полнота стандартной библиотеки.** `Intl.DateTimeFormat/PluralRules`, реальные опции `Intl.NumberFormat` (сейчас жёстко 2 знака), `Array.findLast/flatMap/copyWithin`, `Object.getOwnPropertyDescriptor`, `String.matchAll/normalize`, полные ловушки `Proxy`, `Object.freeze` для DOM.
   - Реализация: `crates/ferrum-js/src/interp.rs` — `install_globals()` (135), `object_prop` (~1770), `math_prop()` (3078), `array_prop()` (3102), `string_prop()` (2986).

## Порядок выкатки

P0: 1 → 2 → 3. Далее P1: 4, 5, 6, 7, 8. P2 — по запросу. Без P0-1 и P0-2 страницы SPA/YouTube/GitHub остаются статичной картинкой даже при корректном CSS.
