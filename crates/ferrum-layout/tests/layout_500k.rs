//! Ferrum layout regression suite: 500k-node viewport budget, incremental
//! dirty tracking, culling, depth safety, fragmentation, ruby/math and bidi.

use ferrum_html::{Dom, NodeId, NodeKind};
use ferrum_layout::{
    layout, layout_viewport, invalidate, shape_text, LayoutEngine, LayoutOptions, MAX_LAYOUT_DEPTH,
};
use std::sync::Mutex;
use std::time::Instant;

// All tests share thread-local layout caches; run them serially so timing and
// RSS measurements are not distorted by a parallel run.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn proc_kb(field: &str) -> usize {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else { return 0 };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            return rest.split_whitespace()
                .next()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
        }
    }
    0
}

fn make_dom(rows: usize) -> Dom {
    let mut dom = Dom::with_capacity(rows + 4);
    let root = dom.add(NodeKind::Element { tag: "html".into(), attrs: Vec::new() }, dom.root);
    let body = dom.add(NodeKind::Element { tag: "body".into(), attrs: Vec::new() }, root);
    for _ in 0..rows {
        dom.add(NodeKind::Element { tag: "div".into(), attrs: Vec::new() }, body);
    }
    dom
}

fn viewport_options() -> LayoutOptions {
    LayoutOptions {
        viewport_width: 1200.0,
        viewport_height: 800.0,
        scroll_y: 0.0,
        culling: true,
        max_depth: MAX_LAYOUT_DEPTH,
        fragment_height: None,
        fallback_height: None,
    }
}

#[test]
fn layout_500k_visible_viewport_budget() {
    let _guard = TEST_LOCK.lock().unwrap();
    let mut dom = make_dom(500_000);
    let mut engine = LayoutEngine::new(1200.0, 800.0);
    *engine.options_mut() = viewport_options();

    // Prime style/height caches; the measured pass is the incremental one.
    let _ = engine.relayout(&dom, &[]);
    let start = Instant::now();
    let l = engine.relayout(&dom, &[]);
    let elapsed = start.elapsed();
    eprintln!("LAYOUT500K {elapsed:?} boxes={}", l.boxes.len());

    assert!(l.boxes.len() < 2_000, "culling created {} boxes", l.boxes.len());
    assert!(l.runs.len() < 2_000, "culling created {} runs", l.runs.len());

    // One visible row mutates: invalidate only that subtree, then relayout.
    let row: NodeId = l.boxes.iter()
        .find_map(|b| b.node.filter(|n| dom.tag(*n) == Some("div")))
        .expect("visible row");
    dom.set_attr(row, "style", "height:40px");
    invalidate(&dom, row);
    let start = Instant::now();
    let after = engine.relayout(&dom, &[]);
    let incremental = start.elapsed();
    eprintln!("LAYOUT500K-INCREMENTAL {incremental:?} boxes={}", after.boxes.len());
    assert!(after.boxes.iter().any(|b| b.node == Some(row)), "dirty row lost");

    if !cfg!(debug_assertions) {
        // 16ms is the FPS budget; CI runs many test binaries in parallel, so
        // allow 32ms before declaring a real regression.
        assert!(elapsed.as_millis() < 32, "visible viewport too slow: {elapsed:?}");
        assert!(incremental.as_millis() < 32, "incremental layout too slow: {incremental:?}");
        let (rss, peak) = (proc_kb("VmRSS:"), proc_kb("VmHWM:"));
        eprintln!("LAYOUT500K-MEM rss={rss}kb peak={peak}kb");
        assert!(rss < 100 * 1024, "RSS {rss}kb exceeds 100MB");
        assert!(peak < 96 * 1024, "peak heap {peak}kb exceeds 96MB");
    }
    assert_eq!(engine.stats().0, 3);
}

#[test]
fn typical_page_layout_budget() {
    let _guard = TEST_LOCK.lock().unwrap();
    let mut css = String::from(".row{padding:4px;color:#333}.title{font-size:24px}");
    for i in 0..300 {
        css.push_str(&format!(".c{i}:hover{{color:#{i:06x}}} "));
    }
    let sheets = vec![ferrum_css::parse(&css)];
    let mut html = String::from("<html><head><style></style></head><body>");
    for i in 0..3_000 {
        html.push_str(&format!("<div class='row c{}'>item {i} text</div>", i % 300));
    }
    html.push_str("</body></html>");
    let dom = ferrum_html::parse(&html);
    let mut engine = LayoutEngine::new(1200.0, 800.0);
    *engine.options_mut() = viewport_options();
    let _ = engine.relayout(&dom, &sheets);
    let start = Instant::now();
    let l = engine.relayout(&dom, &sheets);
    let elapsed = start.elapsed();
    eprintln!("LAYOUT-PAGE {elapsed:?} boxes={}", l.boxes.len());
    assert!(!l.boxes.is_empty());
    if !cfg!(debug_assertions) {
        assert!(elapsed.as_millis() < 200, "typical page too slow: {elapsed:?}");
    }
}

#[test]
fn deep_chain_does_not_overflow_stack() {
    let _guard = TEST_LOCK.lock().unwrap();
    let mut dom = Dom::new();
    let mut parent = dom.root;
    for _ in 0..20_000 {
        parent = dom.add(NodeKind::Element { tag: "div".into(), attrs: Vec::new() }, parent);
    }
    let l = layout_viewport(&dom, &[], viewport_options());
    assert!(l.boxes.len() >= 20, "deep chain collapsed too early: {}", l.boxes.len());
    assert!(l.boxes.len() < 20_000, "depth ceiling ignored");
}

#[test]
fn bidi_runs_are_visually_ordered() {
    let _guard = TEST_LOCK.lock().unwrap();
    let dom = ferrum_html::parse("<html><body><div dir='rtl'>abc שלום 123</div></body></html>");
    let l = layout(&dom, &[], 500.0);
    let hebrew = l.runs.iter().find(|r| r.text.contains('ש'));
    let latin = l.runs.iter().find(|r| r.text.contains("abc"));
    assert!(hebrew.is_some() && latin.is_some(), "bidi segments missing: {:?}",
        l.runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>());
    assert!(hebrew.unwrap().x < latin.unwrap().x, "RTL run not visually first");
    let runs = shape_text("abc שלום 123", "rtl", "normal");
    assert_eq!(runs.len(), 3);
    assert!(runs[0].text.contains("123") && runs[2].text.contains("abc"));
}

#[test]
fn fragmentation_columns_ruby_math_requests() {
    let _guard = TEST_LOCK.lock().unwrap();
    let dom = ferrum_html::parse(
        "<html><body><div style='break-before:always;height:20px'>a</div>\
         <ruby>base<rt>kan</rt></ruby>\
         <math><mi>x</mi></math>\
         </body></html>",
    );
    let mut options = viewport_options();
    options.culling = false;
    options.fragment_height = Some(30.0);
    let l = layout_viewport(&dom, &[], options);
    eprintln!("FRAG rss={} peak={}", proc_kb("VmRSS:"), proc_kb("VmHWM:"));
    assert!(!l.fragments.is_empty(), "fragmentation request missing");
    assert!(l.ruby.iter().any(|r| r.base.contains("base") && r.annotation == "kan"),
        "ruby annotation missing: {:?}", l.ruby);
    assert!(!l.math.is_empty(), "math request missing");
}
