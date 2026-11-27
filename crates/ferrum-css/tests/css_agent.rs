//! Modern CSS subset coverage: nesting, container queries, color-mix(),
//! clamp() and :has() basics.

use ferrum_css::{compute, matches_selector, parse, parse_color, specificity, Display};
use ferrum_html::Dom;

fn dom(html: &str) -> Dom { ferrum_html::parse(html) }

#[test]
fn nested_rules_flatten_with_parent_lists_and_trailing_declarations() {
    let sheet = parse(".a,.b{color:red;&:hover{color:blue}.child{padding:4px}color:green}");
    let selectors: Vec<&str> = sheet.rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(selectors.contains(&".a"), "{selectors:?}");
    assert!(selectors.contains(&".b"), "{selectors:?}");
    assert!(selectors.contains(&".a:hover"), "{selectors:?}");
    assert!(selectors.contains(&".b:hover"), "{selectors:?}");
    assert!(selectors.contains(&".a .child"), "{selectors:?}");
    let base = sheet.rules.iter().find(|r| r.selector == ".a").unwrap();
    assert_eq!(base.declarations.last().unwrap().1, "green");
}

#[test]
fn nested_media_keeps_parent_and_condition() {
    let sheet = parse(".card{@media (min-width: 400px){&:hover{color:red}}}");
    let rule = sheet.rules.iter().find(|r| r.selector == ".card:hover").unwrap();
    assert_eq!(rule.media.as_deref(), Some("(min-width: 400px)"));
}

#[test]
fn container_query_filters_by_parent_width() {
    let sheet = parse("@container (min-width: 400px){.x{color:red}}\
                       @container (min-width: 600px){.x{color:blue}}");
    let d = dom("<div style='width:500px'><span class=x>t</span></div>");
    let div = d.query_selector("div").unwrap();
    let span = d.query_selector("span").unwrap();
    let parent = compute(&d, div, &[], None);
    let child = compute(&d, span, &[sheet], Some(&parent));
    assert_eq!(child.color, 0xffff_0000);
}

#[test]
fn color_mix_and_clamp_apply() {
    assert_eq!(parse_color("color-mix(in srgb, red, blue)"), Some(0xff800080));
    let d = dom("<div style='width:clamp(100px, 50%, 300px)'>x</div>");
    let id = d.query_selector("div").unwrap();
    let s = compute(&d, id, &[], None);
    assert_eq!(s.width, Some(300.0));
}

#[test]
fn has_matches_and_specificity() {
    let d = dom("<div id=c><span class=tag>x</span></div><div id=p><p>y</p></div>");
    let c = d.by_id("c").unwrap();
    let p = d.by_id("p").unwrap();
    assert!(matches_selector(&d, c, "div:has(> .tag)"));
    assert!(!matches_selector(&d, p, "div:has(> .tag)"));
    assert!(matches_selector(&d, c, "div:has(.tag)"));
    assert!(specificity("div:has(.tag)") > specificity("div"));
}

#[test]
fn default_styles_unchanged() {
    let d = dom("<div><p>x</p></div>");
    let div = d.query_selector("div").unwrap();
    let s = compute(&d, div, &[], None);
    assert_eq!(s.display, Display::Block);
}
