# PERF_LAYOUT — профиль layout на Wikipedia

Кратко. Измерен `ferrum_layout::layout` на реальной странице Wikipedia (Rust article, 1.08 MB HTML + 229 KB CSS, 2547 правил) и Main Page. Исходники не менялись.

## Метод

Внешний харнесс `/tmp/opencode/ferrum-perf` (path-зависимости на crates репозитория), сборка `--release` с `-C force-frame-pointers=yes -C debuginfo=1`. Замеры: `Instant` + глобальный аллокатор-счётчик; CPU — signal sampler 1 мс (RIP + frame-pointer stack), symbolize через `addr2line`. Счётчик аллокаций добавляет ~1–2% шума; относительные доли устойчивы.

Два режима: как в браузере (`main.rs`: DOM обрезается до 1200 узлов) и полный DOM без обрезки.

## Цифры

| Сценарий | Узлов / элементов | layout | аллокации | байт аллок | boxes / runs |
|---|---:|---:|---:|---:|---:|
| Rust, cap=1200 | 1200 / 931 | 2.25–4.0 s (шум) | 9.5–9.8 M | 200–350 MB | 42 / 32 |
| Rust, полный DOM | 16323 / 9836 | **45.5 s** | **193.7 M** | **4.70 GB** | 739 / 19675 |
| Main Page, cap=1200 | 1200 / 794 | 2.52 s | 14.0 M | 461 MB | 146 / 1486 |

Парсинг HTML/CSS быстрый: 23–46 мс и 3–7 мс соответственно. Не hotspot.

Отдельный микрозапрос «один проход всех правил по всем элементам» (quick_possible + matches_selector): Rust cap — 2.37 M проверок за 1.15–1.76 s; полный DOM — 25.05 M проверок за 15.6 s. layout делает такой проход как минимум трижды на узел (`collect_counter_values`, `child_style`, `declarations`), плюс `compute` по отфильтрованному списку.

## Горячие точки (cap Rust, 2297 сэмплов; 1816 в бинарнике, остальное libc)

| Функция | inclusive | что делает |
|---|---:|---|
| `ferrum_css::quick_possible` | 51.6% | `rsplit`, `split([':', '['])`, `split_whitespace().any` на каждом правиле каждого узла |
| `ferrum_layout::selector_matches` | 37.6% | разбор селектора, `Vec<&str>` из `split_whitespace`, обход предков |
| `ferrum_layout::simple_selector_matches` | 28.7% | `to_string`, `clone`, `format!(":{name}(")`, `find`, `split(':')` |
| `alloc::fmt::format` | 9.4% | в основном `take_pseudo` → `format!(":{name}(")` на каждый токен |
| libc malloc/free | 27.7% | хвост от строковых аллокаций выше |

Self-топ: `str::is_contained_in` 19.1%, `Split<IsWhitespace>` 10.8%, `quick_possible` 6.2%, `SplitInternal` 4.6+3.7%, `selector_matches` 4.7%, `simple_selector_matches` 3.9%.

Не hotspot: `measure_styled`. Прогрев шрифтов — фиксированные ~348 мс / 800 MB и не зависит от числа слов (618 или 8000 слов — одно время); после прогрева 618 слов за 0.05 мс (~80 нс/вызов), сырой `measure_text` — 0.8 мс. Оптимизировать хеширование `WIDTH_CACHE` бессмысленно.

## Патчи с оценкой

1. **P1 — предвычисление селекторов.** В `ferrum-css` при `parse` сохранить в `Rule` правый простой селектор (tag/class/id), флаги advanced/attribute/pseudo и разбитые части; в `quick_possible` убрать `split_whitespace().any` и повторный `rsplit`, в layout — готовые токены вместо `split_whitespace`. Ожидаемо **1.8–2.2×** layout: полный DOM 45 s → 20–25 s. Основа: 51.6% inclusive на `quick_possible`.

2. **P2 — один проход declarations на узел.** `collect_counter_values` вызывается для всех узлов и каждый раз делает `declarations()`; затем то же делает `child_style`, затем `declarations()` внутри `declared_len`/`declared_string`/`text_items`. Передавать уже посчитанный `&[(String,String)]` вниз и включить счётчики только если в CSS есть `counter-reset/increment` (в википедии есть, но Rules можно отфильтровать заранее). **−25–40%**: full 45 s → 27–34 s.

3. **P3 — убрать клон `Stylesheet` в `child_style`.** Сейчас на каждый элемент строится `Vec<Stylesheet>` с клонами подходящих правил и вызывается `compute`. Фильтровать по ссылкам (`&Rule`) или передавать битовую маску правил. **−10–20%** и резкое падение аллокаций (сотни MB на layout).

4. **P4 — zero-copy в `selector_matches`/`simple_selector_matches`.** Работать со срезами `&str`,убрать `format!` из `take_pseudo` (заменить на `strip_prefix` + ручной поиск `(`), не collecting `Vec<&str>`. **−10–20%** (9.4% только на `format!`).

P1 и P2 пересекаются по одному и тому же циклу; вместе реалистично **3–4×** на full DOM (45 s → 12–18 s), затем P3/P4 дают ещё ~10–15%. Порядок: P1 → P2 → P3 → P4.

## Воспроизведение

HTML/CSS скачаны в `/tmp/opencode/perf-data/{rust,main}.{html,_ext0.css,_ext1.css,_inline.css}`. Харнесс и бинарник: `/tmp/opencode/ferrum-perf`, `/tmp/opencode/perf-target/release/ferrum-perf`.

```bash
/tmp/opencode/perf-target/release/ferrum-perf rust cap 2 profile   # сэмплы в rust-cap-samples.txt
/tmp/opencode/perf-target/release/ferrum-perf rust full 1
/tmp/opencode/perf-target/release/ferrum-perf main cap 1
```

В first line сэмплов `#BASE` — старт r-x отображения; для `addr2line` нужно вычесть `0x2b000` (vmaddr текстового LOAD).
