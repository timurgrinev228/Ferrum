# Поддерживаемые возможности Ferrum (0.1)

Это живой список того, что реально работает в движке.

## Сеть
- HTTP/1.1, keep-alive close, redirect'ы, cookie jar, chunked transfer.
- Content-Encoding: gzip, deflate (собственный inflate).
- HTTPS: собственный TLS 1.3 (X25519, AES-128-GCM, ChaCha20-Poly1305,
  ECDSA P-256 / RSA PKCS#1 v1.5 и PSS, X.509 + системные корни).
  Пока включён временный `curl`-fallback для тела ответа, пока
  дорабатываются application traffic secrets.

## HTML / DOM
- Токенайзер и tree builder: doctype, комментарии, void-элементы,
  script/style/title raw text, неявные html/head/body.
- DOM: `getElementById`, `querySelector`/`querySelectorAll` (tag/class/id,
  потомки, `>`, простые псевдоклассы), `createElement`, `appendChild`,
  `setAttribute`, `textContent`, `innerHTML`, `classList`, `style`, события.

## CSS
- Селекторы: tag, `.class`, `#id`, `[attr]`, `:first-child`, `:last-child`,
  комбинации и потомки, списки через запятую.
- Каскад по специфичности, inline style, наследование шрифта/цвета.
- Свойства: display, width/height, margin/padding/border, color/background,
  font-size/family/weight/style, text-align/decoration, line-height, opacity,
  overflow, базовый flex.

## JavaScript
- Переменные `var/let/const`, функции, замыкания, стрелочные функции,
  объекты и методы, массивы, `for`, `for..in`, `for..of`, `while`, `do..while`,
  `if`, `try/catch/finally`, `throw`, `break/continue`, тернарный оператор.
- Примитивы, числа/строки/булевы, `+ - * / % **`, сравнения, `&& || ??`,
  побитовые операции.
- Встроенные: `console`, `Math`, `JSON.stringify/parse`, `parseInt/parseFloat`,
  `String`/`Number`/`Boolean`, `Array`, `setTimeout/setInterval`.
- DOM bindings и события (click, input и т.п.).

## Медиа
- Изображения: PNG (собственный decoder/encoder), BMP, JPEG, GIF, WebP.
- Аудио: WAV PCM (собственный), MP3/OGG и др. через ffmpeg fallback.
- Видео: извлечение кадров через ffmpeg fallback.

## Рендер
- Собственный RGBA-растеризатор: прямоугольники, границы, линии, blended alpha,
  скругления, тени, text-shadow, пунктирные границы.
- Таблицы (colspan/rowspan/caption), формы (input/button/textarea/select/checkbox),
  flexbox (wrap/gap), grid (areas/place-items), позиционирование
  relative/absolute/sticky/fixed, overflow/clip-path/mask, CSS-переменные.
- Псевдоэлементы, счётчики, @media, @keyframes и интерполяция анимаций.
- SVG: rect/circle/ellipse/line/polyline/polygon/path (дуги и кривые), text,
  image/use, градиенты, transform/filter.
- Фоновые изображения, object-fit, анимации и video poster (первый кадр).
- TTF-шрифты через `fontdue` с кириллицей и символами, кэш глифов,
  реальные метрики и переносы строк.

## Ограничения
- Нет WebGL, canvas, полноценного SVG, HTTP/2, современного CSS Grid,
  регулярных выражений в JS, модулей и class-синтаксиса.
- Ошибки JS не останавливают загрузку страницы — показывается то, что удалось разобрать.
