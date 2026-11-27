# WEB_COMPAT — blockers современных сайтов и план патчей

Снимок текущего кода (2026-11-27). Источник истины — `crates/**`, а не `README.md` / `STATUS.md` / `docs/SUPPORT.md`: они частично устарели (например, в JS уже есть классы, деструктуринг, `Map/Set`, `optional chaining`, но `SUPPORT.md` это не отражает). Ссылки ниже — по символам/функциям, без номеров строк: деревья меняются параллельно.

## Кросс-платформенные blockers

| ID | Блокер (где в коде) | Эффект |
|---|---|---|
| B1 | `ferrum::load_page`: дом обрезается до **1200 узлов**; не более **4** `<link>`, **4** `<script>`, **24** `<img>`, **16** background/srcset/SVG; `@import`, `preload`, `modulepreload` не загружаются | SPA-оболочки YouTube/GitHub/Gmail теряют большую часть дерева и ресурсов до JS |
| B2 | Загрузка скриптов: `type=module`, `nomodule`, `defer`, `async` игнорируются; все скрипты выполняются одним пакетом; нет `DOMContentLoaded`/`load`, `document.write`, порядком парсера | Любой модульный бандл падает с parse error; `run_scripts()` возвращает `Err` и остальные скрипты не выполняются |
| B3 | JS-движок: нет модулей (`import`/`export`/top-level await), `history`/`pushState`, `WebSocket`, `EventSource`, `XMLHttpRequest`, `serviceWorker`, `WebAssembly`, `Proxy/Reflect`, `structuredClone`; RegExp-литерал лексерится в непрозрачную строку | Современные фреймворки, SPA-роутинг, live-обновления и валидация форм не работают |
| B4 | `setTimeout`/`setInterval` — одноразовые записи в `listeners["timer"]`, все сразу draining в `run_timers()`; `requestAnimationFrame` и microtasks тоже drainятся один раз; `Promise` — фейковый объект с синхронным `then`, нет `new Promise`, `.catch`, `.finally`, rejection-логики | Асинхронная инициализация приложения, polling, debounce, анимации и цепочки запросов не исполняются |
| B5 | `fetch`: синхронный блокирующий GET без method/headers/body/credentials/Response.clone/stream; при `https://` принудительно `client.insecure()`. Нет CORS-модели | POST/авторизация/API не работают; TLS-проверка отключается для всех fetch |
| B6 | GUI не диспатчит DOM-события: клик по кнопке/элементу формы только ищет `<a href>` в `link_at()`; нет wheel/scroll, focus/blur, keyboard/submit events, выделения текста, маски пароля, вкладок | Кнопки SPA, формы логина, скролл страницы и «внутренние» переходы мертвы |
| B7 | Cookie: `Client.cookies: HashMap<name,value>` — один name на все домены; нет SameSite/HttpOnly/partitioned; `document.cookie` записывается только в локальную строку `Interp`, обратно в jar не попадает | Междоменные auth-флоу (Google → Gmail, GitHub) ломаются; JS-токены теряются |
| B8 | HTTP/TLS: только HTTP/1.1, ALPN — только `http/1.1`; нет h2/h3, Brotli/zstd, HSTS, cache, Referer/Accept-Language; charset игнорируется (`String::from_utf8_lossy`); любой TLS-сбой тихо уходит в `curl_fallback` | Медленные/частично отличающиеся ответы, скрытые ошибки стека, неверная кодировка |
| B9 | CSS/DOM matching: `matches_selector()` не понимает `~`; неизвестный псевдокласс в `match_simple()` возвращает `true` (`:hover`, `:focus`, `:is/:where/:host` всегда совпадают); `:has()` частично; viewport в `matchMedia`/`innerWidth` захардкожен 1024×768 | Неверные стили интерактивных состояний, сломанные адаптивные/компонентные селекторы |
| B10 | Ресурсы: `decode_webp()` — заглушка, AVIF не сниффится; внешний SVG не декодируется; SVG `path` в рендере — «разбить по пробелам и параметрить числа», команды теряются; нет `@font-face`/WOFF2 (только системные TTF); `<iframe>` — плейсхолдер с текстом `iframe`; видео — один кадр через ffmpeg вместо `<video>` | Иконки, аватары, шрифты, превью и плеер отсутствуют/искажены |
| B11 | Layout/render: `display:grid` приводится к flex; subgrid частично; нет скролл-офсета и реального viewport в layout; canvas только записывает команды, не растеризует; нет WebGL | Длинные страницы недоступны; сетки и canvas-виджеты не соответствуют сайту |

## По сайтам

| Сайт | Что ломается первым | Blocker'ы |
|---|---|---|
| **YouTube** | Не загружается плеер: обрезанное дерево и ≤4 скриптов, module-бандлы не парсятся, кастомные элементы (`ytd-*`) и Shadow DOM отсутствуют. Видео не играет (только первый кадр → data-URI `<img>`), нет MSE/событий времени; превью WebP/AVIF; нет скролла и SPA-навигации | B1, B2, B3, B4, B5, B6, B10, B11 |
| **Wikipedia** | Лучший кейс: статья частично читаема, но длинные страницы обрезаются и не скроллятся. Иконки SVG кривые, шрифты WOFF2 не грузятся, `:is/:where/~/hover` дают неверные стили, внешние CSS сверх 4 и `@import` игнорируются; JS-улучшения (поиск, TOC) не работают | B1, B6, B9, B10, B11 |
| **GitHub** | React-бандлы на ES-модулях; нет кликов по кнопкам/forms, нет POST/headers в `fetch`, cookie-коллизии и JS→jar writeback убивают логин. WebP-аватары и SVG-иконки, `:has()` частично, захардкоженный viewport, длинные страницы без скролла | B1, B2, B3, B4, B5, B6, B7, B9, B10, B11 |
| **Gmail** | Вход недоступен: нет form submit/POST, cookie-менеджер одноключевой без SameSite/partitioned, изменения `document.cookie` не уходят в HTTP; дальше — module-код, Promise/fetch/timers, WebSocket, history SPA; `localStorage` живёт только до следующей загрузки | B3, B4, B5, B6, B7, B8, B1, B2 |

## План патчей по crates

### P0 — без этого сайт не инициализируется

| Crate | Патч | Снимает |
|---|---|---|
| `ferrum` | Убрать/поднять кап 1200 узлов и лимиты 4/4/24/16; грузить все stylesheet, включая рекурсивный `@import`, `preload`; уважать `type/defer/async/nomodule`; передавать реальный viewport в JS и layout; диспатчить реальные click/input/focus/keydown/submit/wheel в `Interp`; скролл-офсет в `render_page`; писать `document.cookie` обратно в `Client` | B1, B2, B6 |
| `ferrum-js` | Настоящий event loop: task queue с задержками/интервалами, microtask checkpoint, rAF per frame; реальный `Promise` (executor, `catch/finally/all/race/settle`, rejections); async `fetch` с method/headers/body/credentials, `Response.clone/json/text/headers`, без `insecure()`; загрузчик модулей с графом зависимостей и top-level await; `history.pushState`, form submit, `Proxy/Reflect`, RegExp; EventTarget-события для кнопок/форм | B2, B3, B4, B5 |
| `ferrum-http` | Jar по ключу `(domain, path, name)` + SameSite/HttpOnly/partitioned + export/import из JS; HTTP/2 через ALPN `h2` (или честный отказ от `curl_fallback` с диагностикой); Brotli/zstd; charset из `Content-Type`; Referer/Accept-Language; настраиваемые таймауты | B7, B8 |

### P1 — контент и интерактив

| Crate | Патч | Снимает |
|---|---|---|
| `ferrum-html` | Полные adoption agency rules, `template.content` API, хуки `customElements`/shadow root/slot, загрузка `<iframe>` вместо плейсхолдера; `~` и честный `false` для неизвестных псевдоклассов | B9, часть B1 |
| `ferrum-css` | `:is/:where/:has` и `~` по спецификации, передача состояния `:hover/:focus/:checked` из UI, реальные viewport-единицы, `@font-face` collection, `color-mix/oklch/lch`, полный layer/container order | B9 |
| `ferrum-layout` | Настоящий grid вместо remap в flex, sticky/scroll offset и `scrollIntoView`, `@media` от реального размера, парсер SVG-команд (`M/L/C/Q/A/Z`), обработка external SVG | B10, B11 |
| `ferrum-image` / `ferrum-codec` | WebP и AVIF decoder (свой или ffmpeg fallback для still), анимация GIF/WebP в кадровом цикле, видео как timeline с событиями вместо одного кадра | B10 |

### P2 — паритет с production-браузером

| Crate | Патч |
|---|---|
| `ferrum-render` / `ferrum` | Растеризация canvas-команд, WOFF/WOFF2 через `fontdue` или системный fallback, выделение текста, password input, вкладки/zoom/download, тач-события |
| `ferrum-tls` | ALPN `h2`, сессионный resumption, ECH/GREASE и более близкий к браузерному ClientHello; убрать зависимость от `curl` |

Итог: в текущем виде YouTube/GitHub/Gmail не проходят инициализацию; Wikipedia даёт частичный статический рендер первого экрана. Минимум для любого прогресса — P0 в `ferrum` + `ferrum-js`.
