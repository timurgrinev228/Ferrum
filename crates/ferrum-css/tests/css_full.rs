//! Full CSS coverage: modern selectors, at-rules, values, logical properties,
//! COW computed style and the 100k-rule / 100k-node matching budget.

use std::fmt::Write as _;
use std::time::Instant;

use ferrum_css::{
    compute, compute_ref, compute_with_context, eval_length, matches_selector, parse, parse_color,
    supports_ok, StyleContext, StyleResolver,
};
use ferrum_html::{Attr, Dom, NodeId, NodeKind};

fn dom(html: &str) -> Dom { ferrum_html::parse(html) }

fn first(d: &Dom, selector: &str) -> NodeId {
    d.query_selector(selector).unwrap_or_else(|| panic!("no node for {selector}"))
}

fn make(d: &mut Dom, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let attrs = attrs.iter().map(|(k, v)| Attr((*k).into(), (*v).into())).collect();
    d.add(NodeKind::Element { tag: tag.into(), attrs }, d.root)
}

#[test]
fn modern_selectors_and_pseudo_classes() {
    let d = dom(
        "<div id=wrap lang=en-US dir=rtl>\
           <a id=link href='/x'>x</a>\
           <ul><li class='x'>1</li><li>2</li><li class='x'>3</li><li class='x'>4</li></ul>\
         </div>",
    );
    let wrap = first(&d, "#wrap");
    let link = first(&d, "#link");
    let items = d.query_selector_all("li");

    assert!(matches_selector(&d, link, ":is(#link, .missing)"));
    assert!(matches_selector(&d, link, "a:where(#nope, #link)"));
    assert!(!matches_selector(&d, link, "a:not([href], .x)"));
    assert!(matches_selector(&d, wrap, "div:has(> ul > li.x)"));
    assert!(matches_selector(&d, wrap, "div:has(:scope > a)"));

    // `of S` filter participates in An+B counting.
    assert!(matches_selector(&d, items[0], "li:nth-child(2n+1 of .x)"));
    assert!(!matches_selector(&d, items[2], "li:nth-child(2n+1 of .x)"));
    assert!(matches_selector(&d, items[3], "li:nth-child(2n+1 of .x)"));
    assert!(matches_selector(&d, items[0], "li:nth-last-child(4)"));
    assert!(matches_selector(&d, items[2], "li:nth-of-type(3)"));

    // Attribute operators, including case-insensitive matching.
    let d2 = dom("<p id=a lang='en-US' data-x='one two three' data-v='a-b-c'></p>");
    let a = first(&d2, "#a");
    assert!(matches_selector(&d2, a, "[lang|='en']"));
    assert!(matches_selector(&d2, a, "[data-x~=two]"));
    assert!(matches_selector(&d2, a, "[data-x^='one']"));
    assert!(matches_selector(&d2, a, "[data-x$='three']"));
    assert!(matches_selector(&d2, a, "[data-x*='wo t']"));
    assert!(matches_selector(&d2, a, "[LANG='EN-us' i]"));

    assert!(matches_selector(&d, link, "a:link"));
    assert!(matches_selector(&d, link, "a:any-link"));
    assert!(!matches_selector(&d, link, "a:hover"));
    assert!(!matches_selector(&d, link, "a:visited"));
    assert!(matches_selector(&d, link, "div :lang(en)"));
    assert!(matches_selector(&d, wrap, "div:dir(rtl)"));
    // Pseudo-elements do not disqualify the originating element.
    assert!(matches_selector(&d, link, "a::before"));
    assert!(matches_selector(&d, link, "a::after"));
}

#[test]
fn at_rules_cascade_and_context() {
    let layered = vec![parse(
        "@layer reset, theme;@layer reset{#x{color:#ff0000}}\
         @layer theme{div{color:#0000ff}}div{background:#00ff00}",
    )];
    let d = dom("<div id=x>x</div>");
    let s = compute(&d, first(&d, "div"), &layered, None);
    assert_eq!(s.color, 0xff00_00ff, "later layer wins over id specificity");
    assert_eq!(s.background, 0xff00_ff00);

    let media = vec![parse(
        "@media (min-width: 900px){div{color:#ff0000}}\
         @media (max-width: 900px){div{background:#0000ff}}",
    )];
    let narrow = StyleContext { viewport_width: 800.0, ..StyleContext::default() };
    let wide = StyleContext { viewport_width: 1000.0, ..StyleContext::default() };
    let id = first(&d, "div");
    let s = compute_with_context(&d, id, &media, None, &narrow);
    assert_eq!(s.color, 0xff00_0000, "min-width:900px must not apply at 800px");
    assert_eq!(s.background, 0xff00_00ff);
    let s = compute_with_context(&d, id, &media, None, &wide);
    assert_eq!(s.color, 0xffff_0000);
    assert_eq!(s.background, 0, "max-width:900px must not apply at 1000px");

    let containers = vec![parse("@container (width > 400px){span{color:#ff0000}}")];
    let cd = dom("<div style='width:500px'><span>x</span></div>");
    let parent = compute(&cd, first(&cd, "div"), &[], None);
    let child = compute(&cd, first(&cd, "span"), &containers, Some(&parent));
    assert_eq!(child.color, 0xffff_0000, "range syntax in @container");

    assert!(supports_ok("(color: red) and (display: grid)"));
    assert!(!supports_ok("(color: red) and (no-such: x)"));
    assert!(supports_ok("(no-such: x) or (display: grid)"));
    assert!(!supports_ok("not ((color: red) and (display: grid))"));
    let supported = vec![parse(
        "@supports (color: red) and (display: grid){div{color:#ff0000}}\
         @supports not (no-such: x){div{background:#00ff00}}",
    )];
    let s = compute(&d, id, &supported, None);
    assert_eq!(s.color, 0xffff_0000);
    assert_eq!(s.background, 0xff00_ff00);

    let face_sheet = parse(
        "@font-face{font-family:'Inter';src:url('/i.woff2') format('woff2');\
         font-weight:400;font-display:swap;unicode-range:U+0000-00FF}",
    );
    let faces = face_sheet.font_faces();
    assert_eq!(faces.len(), 1);
    assert_eq!(faces[0].family, "Inter");
    assert!(faces[0].src.contains("url('/i.woff2')"));
    assert_eq!(faces[0].display, "swap");
    assert_eq!(faces[0].unicode_range, "U+0000-00FF");

    let sheet = parse("@keyframes fade{from{opacity:0}to{opacity:1}}");
    assert_eq!(sheet.keyframes.len(), 1);
    assert_eq!(sheet.keyframes[0].name, "fade");
    assert_eq!(sheet.keyframes[0].steps.len(), 2);
}

#[test]
fn math_custom_properties_and_color_spaces() {
    assert_eq!(eval_length("calc(100% - 2em)", 16.0, 200.0), Some(168.0));
    assert_eq!(eval_length("clamp(10px, calc(2 * 20px), 100px)", 16.0, 800.0), Some(40.0));
    assert_eq!(eval_length("min(340px, 50%)", 16.0, 800.0), Some(340.0));
    assert_eq!(eval_length("max(100px, 40%)", 16.0, 800.0), Some(320.0));
    assert_eq!(eval_length("calc(100vw - 10vh)", 16.0, 800.0), Some(1208.0));

    let vars = vec![parse(
        ":root{--brand:#ff0000;--size:20px}\
         .box{color:var(--brand);font-size:var(--size,12px);padding:var(--missing,3px)}",
    )];
    let d = dom("<div class=box>x</div>");
    let s = compute(&d, first(&d, "div"), &vars, None);
    assert_eq!(s.color, 0xffff_0000);
    assert_eq!(s.font_size, 20.0);
    assert_eq!(s.padding.left, 3.0);

    // Registered properties do not inherit when `inherits:false`.
    let reg = vec![parse(
        "@property --local{syntax:'<color>';inherits:false;initial-value:#00ff00}\
         :root{--local:#ff0000}div{color:var(--local)}span{color:var(--local)}",
    )];
    let rd = dom("<div><span>x</span></div>");
    let parent = compute(&rd, first(&rd, "div"), &reg, None);
    let child = compute(&rd, first(&rd, "span"), &reg, Some(&parent));
    assert_eq!(parent.color, 0xffff_0000);
    assert_eq!(child.color, 0xff00_ff00, "non-inherited custom property uses initial value");

    assert_eq!(parse_color("hsl(120 100% 50%)"), Some(0xff00_ff00));
    assert_eq!(parse_color("hwb(120 0% 0%)"), Some(0xff00_ff00));
    assert!(parse_color("oklch(0.7 0.15 30)").is_some());
    assert!(parse_color("lab(50% 40 60)").is_some());
    assert!(parse_color("color(display-p3 1 0 0)").is_some());
    let mixed = parse_color("color-mix(in oklab, red, blue)").unwrap();
    assert_eq!((mixed >> 24) & 0xff, 0xff);
    assert!(((mixed >> 16) & 0xff) > 0 && (mixed & 0xff) > 0, "oklab mix must stay purple");

    let envd = dom("<div style='width:calc(100px + env(safe-area-inset-left))'>x</div>");
    let envs = compute(&envd, first(&envd, "div"), &[], None);
    assert_eq!(envs.width, Some(100.0));
    let attrd = dom("<div data-w='42' style='width:attr(data-w px)'>x</div>");
    let attrs = compute(&attrd, first(&attrd, "div"), &[], None);
    assert_eq!(attrs.width, Some(42.0));
}

#[test]
fn logical_properties_follow_writing_mode_and_direction() {
    let sheets = vec![parse(
        "div{direction:rtl;padding-inline:4px 8px;margin-inline-start:10px;\
         inline-size:120px;inset-inline-start:2px}",
    )];
    let d = dom("<div>x</div>");
    let s = compute(&d, first(&d, "div"), &sheets, None);
    assert_eq!(s.direction, "rtl");
    assert_eq!(s.padding.right, 4.0, "inline-start is right in RTL");
    assert_eq!(s.padding.left, 8.0);
    assert_eq!(s.margin.right, 10.0);
    assert_eq!(s.width, Some(120.0));
    assert_eq!(s.inset.right, 2.0);

    let vertical = vec![parse(
        "div{writing-mode:vertical-rl;block-size:100px;inline-size:50px;\
         margin-block-start:6px}",
    )];
    let s = compute(&d, first(&d, "div"), &vertical, None);
    assert_eq!(s.writing_mode, "vertical-rl");
    assert_eq!(s.width, Some(100.0), "block-size is horizontal in vertical writing mode");
    assert_eq!(s.height, Some(50.0));
    assert_eq!(s.margin.right, 6.0, "block-start is right in vertical-rl");
}

#[test]
fn computed_style_is_copy_on_write() {
    let d = dom("<span>x</span>");
    let id = first(&d, "span");
    let parent = ferrum_css::ComputedStyle::default();
    let borrowed = compute_ref(&d, id, &[], Some(&parent));
    assert!(borrowed.is_borrowed(), "no declarations must not clone the parent");
    assert_eq!(borrowed.font_size, 16.0);

    let sheets = vec![parse("span{color:#ff0000}")];
    let owned = compute_ref(&d, id, &sheets, Some(&parent));
    assert!(!owned.is_borrowed());
    assert_eq!(owned.color, 0xffff_0000);
}

#[test]
fn hundred_thousand_rules_match_hundred_thousand_nodes() {
    let mut css = String::with_capacity(100_000 * 24);
    for i in 0..100_000 {
        writeln!(&mut css, ".c{i}{{color:#ff0000}}").unwrap();
    }
    let t = Instant::now();
    let sheet = parse(&css);
    assert_eq!(sheet.rules.len(), 100_000);
    let parse_time = t.elapsed();

    let t = Instant::now();
    let resolver = StyleResolver::new(vec![sheet]);
    let index_time = t.elapsed();

    let mut d = Dom::new();
    let mut nodes = Vec::with_capacity(100_000);
    for i in 0..100_000 {
        // Unique tags keep ferrum-html's tag index O(1) per insertion.
        let id = make(&mut d, &format!("t{i}"), &[]);
        d.set_attr(id, "class", &format!("c{i}"));
        nodes.push(id);
    }

    let t = Instant::now();
    for &id in &nodes {
        let s = resolver.compute(&d, id, None);
        assert_eq!(s.color, 0xffff_0000);
    }
    let match_time = t.elapsed();

    if !cfg!(debug_assertions) {
        assert!(match_time.as_secs_f64() < 1.0,
            "100k matches took {:?}; parse {:?}, index {:?}", match_time, parse_time, index_time);
    }
}
