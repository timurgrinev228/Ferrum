//! DOM parse budgets: typical page < 80 ms, 500 000 nodes < 500 ms (release),
//! RSS < 100 MB and peak heap < 96 MB.
//!
//! Debug builds print the numbers; release builds enforce them. The 500k
//! markup is plain `<div></div>` repeated: the measurement covers arena,
//! tokenizer and indexes without attribute/text string noise.

use ferrum_html::{parse, HtmlChunkParser};
use std::time::Instant;

const NODES: usize = 500_000;
const RSS_LIMIT_KB: u64 = 100 * 1024;
const HEAP_LIMIT_KB: u64 = 96 * 1024;
const LARGE_LIMIT_MS: u128 = 500;
const TYPICAL_LIMIT_MS: u128 = 80;

#[cfg(target_os = "linux")]
fn peak_rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("VmHWM:") {
            return value.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn peak_rss_kb() -> Option<u64> { None }

fn markup() -> String {
    let mut html = String::with_capacity(NODES * 11);
    for _ in 0..NODES {
        html.push_str("<div></div>");
    }
    html
}

fn typical_page() -> String {
    let mut html = String::from("<!doctype html><html><head><title>Лenta &amp; новости</title><link rel='stylesheet' href='/a.css'><style>.x{color:red}</style></head><body><header id='top' class='site'><nav><a href='/'>Главная</a><a href='/news'>Новости</a></nav></header><main id='content' class='feed'>");
    for i in 0..1500 {
        html.push_str("<article class='card row' id='post-");
        html.push_str(&i.to_string());
        html.push_str("'><h2>Заголовок &quot;");
        html.push_str(&i.to_string());
        html.push_str("&quot;</h2><p>Текст &amp; подробности <a href='/p/");
        html.push_str(&i.to_string());
        html.push_str("'> ссылка</a></p><img src='/i/");
        html.push_str(&i.to_string());
        html.push_str(".png' alt='x'></article>");
    }
    html.push_str("</main><footer>© 2026</footer><script>var x = 1 < 2;</script></body></html>");
    html
}

fn report(label: &str, elapsed_ms: u128, limit_ms: u128, rss_before: Option<u64>) {
    let rss_peak = peak_rss_kb();
    eprintln!("{label}: {elapsed_ms}ms (limit {limit_ms}ms), peak RSS {:?} KB, delta {:?} KB", rss_peak,
              rss_peak.zip(rss_before).map(|(now, before)| now.saturating_sub(before)));
    if !cfg!(debug_assertions) {
        assert!(elapsed_ms < limit_ms, "{label}: parse took {elapsed_ms}ms, limit {limit_ms}ms");
        let peak = rss_peak.expect("VmHWM available on Linux");
        assert!(peak < RSS_LIMIT_KB, "{label}: peak RSS {peak} KB >= {RSS_LIMIT_KB} KB");
        let delta = peak.saturating_sub(rss_before.expect("baseline VmHWM"));
        assert!(delta < HEAP_LIMIT_KB, "{label}: peak heap delta {delta} KB >= {HEAP_LIMIT_KB} KB");
    }
}

#[test]
fn parse_500k_divs_under_budget() {
    let baseline = peak_rss_kb();
    let html = markup();
    let before = peak_rss_kb().or(baseline);
    let started = Instant::now();
    let dom = parse(&html);
    report("one-shot 500k", started.elapsed().as_millis(), LARGE_LIMIT_MS, before);

    assert!(dom.nodes.len() >= NODES, "expected at least {NODES} nodes, got {}", dom.nodes.len());
    assert_eq!(dom.get_elements_by_tag_name("div").len(), NODES);
    assert_eq!(dom.query_selector_all("div").len(), NODES);
}

#[test]
fn streaming_500k_divs_under_budget() {
    let baseline = peak_rss_kb();
    let html = markup();
    let before = peak_rss_kb().or(baseline);
    let started = Instant::now();
    let mut parser = HtmlChunkParser::with_capacity(NODES);
    for chunk in html.as_bytes().chunks(64 * 1024) {
        parser.append_chunk(std::str::from_utf8(chunk).unwrap());
    }
    let dom = parser.finish();
    report("streaming 500k", started.elapsed().as_millis(), LARGE_LIMIT_MS, before);

    assert!(dom.nodes.len() >= NODES);
    assert_eq!(dom.get_elements_by_tag_name("div").len(), NODES);
}

#[test]
fn real_fixture_parse_budget() {
    let html = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/500k.html"))
        .expect("tests/fixtures/500k.html (run scripts/bench.sh bench-500k once)");
    let baseline = peak_rss_kb();
    let started = Instant::now();
    let dom = parse(&html);
    report("real fixture", started.elapsed().as_millis(), LARGE_LIMIT_MS, baseline);
    assert!(dom.nodes.len() >= NODES);
    assert_eq!(dom.get_elements_by_tag_name("div").len(), NODES);
    assert_eq!(dom.attr(dom.by_id("root").unwrap(), "id"), Some("root"));
}

#[test]
fn typical_page_parses_under_80ms() {
    let html = typical_page();
    let started = Instant::now();
    let dom = parse(&html);
    report("typical page", started.elapsed().as_millis(), TYPICAL_LIMIT_MS, peak_rss_kb());
    assert_eq!(dom.get_elements_by_tag_name("article").len(), 1500);
    assert_eq!(dom.title(), "Лenta & новости");
}
