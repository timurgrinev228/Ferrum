//! Selector and cascade coverage for the modern CSS subset.

use ferrum_css::{compute, eval_length, matches_selector, parse, parse_color, supports_ok, Display};
use ferrum_html::{Dom, NodeId};

fn dom(html: &str) -> Dom {
    ferrum_html::parse(html)
}

fn first(dom: &Dom, selector: &str) -> NodeId {
    dom.query_selector(selector).unwrap_or_else(|| panic!("no node for {selector}"))
}

fn all(dom: &Dom, selector: &str) -> Vec<NodeId> {
    dom.query_selector_all(selector)
}

fn channel(color: u32, shift: u32) -> u8 {
    ((color >> shift) & 0xff) as u8
}

fn assert_color_close(color: u32, r: u8, g: u8, b: u8, tolerance: i32) {
    for (actual, expected, name) in [
        (channel(color, 16), r, "r"),
        (channel(color, 8), g, "g"),
        (channel(color, 0), b, "b"),
    ] {
        let delta = actual as i32 - expected as i32;
        assert!(delta.abs() <= tolerance, "{name}: {actual} != {expected}");
    }
    assert_eq!(channel(color, 24), 0xff, "alpha must be opaque");
}

// ---------------------------------------------------------------- selectors

#[test]
fn is_matches_any_alternative() {
    let d = dom("<ul><li class='a'>1</li><li class='b'>2</li><li class='c'>3</li></ul>");
    let items = all(&d, "li");
    assert_eq!(items.len(), 3);
    assert!(matches_selector(&d, items[0], ":is(.a, .b)"));
    assert!(matches_selector(&d, items[1], ":is(.a, .b)"));
    assert!(!matches_selector(&d, items[2], ":is(.a, .b)"));
    assert!(matches_selector(&d, items[2], "li:is(.c, #missing)"));
}

#[test]
fn where_matches_any_alternative() {
    let d = dom("<p class='a'>a</p><p class='b'>b</p><p class='c'>c</p>");
    let items = all(&d, "p");
    assert!(matches_selector(&d, items[0], "p:where(.a, .b)"));
    assert!(matches_selector(&d, items[1], "p:where(.a, .b)"));
    assert!(!matches_selector(&d, items[2], "p:where(.a, .b)"));
}

#[test]
fn not_negates_compound_and_list() {
    let d = dom("<div id='x' class='a b'>x</div><div id='y' class='a'>y</div><div id='z'>z</div>");
    let x = first(&d, "#x");
    let y = first(&d, "#y");
    let z = first(&d, "#z");
    assert!(!matches_selector(&d, x, "div:not(.a)"));
    assert!(matches_selector(&d, z, "div:not(.a)"));
    assert!(!matches_selector(&d, x, "div:not(.a.b)"));
    assert!(matches_selector(&d, y, "div:not(.a.b)"));
    assert!(!matches_selector(&d, x, "div:not(.a, #y)"));
    assert!(matches_selector(&d, z, "div:not(.a, #y)"));
}

#[test]
fn has_child_descendant_and_sibling() {
    let d = dom(
        "<div id='card'><span class='label'>new</span><p>text</p></div>\
         <div id='plain'><p>text</p></div>\
         <p id='lead'>lead</p><span id='tag'>tag</span>",
    );
    let card = first(&d, "#card");
    let plain = first(&d, "#plain");
    let lead = first(&d, "#lead");
    assert!(matches_selector(&d, card, "div:has(> .label)"));
    assert!(!matches_selector(&d, plain, "div:has(> .label)"));
    assert!(matches_selector(&d, card, "div:has(.label)"));
    assert!(!matches_selector(&d, plain, "div:has(.label)"));
    assert!(matches_selector(&d, lead, "p:has(+ span)"));
    assert!(!matches_selector(&d, plain, "div:has(> .missing)"));
}

#[test]
fn nth_child_keywords_and_formulas() {
    let d = dom("<ul><li>1</li><li>2</li><li>3</li><li>4</li><li>5</li></ul>");
    let items = all(&d, "li");
    assert!(matches_selector(&d, items[0], "li:nth-child(odd)"));
    assert!(matches_selector(&d, items[1], "li:nth-child(even)"));
    assert!(matches_selector(&d, items[1], "li:nth-child(2)"));
    assert!(matches_selector(&d, items[1], "li:nth-child(2n)"));
    assert!(matches_selector(&d, items[2], "li:nth-child(2n+1)"));
    assert!(matches_selector(&d, items[4], "li:nth-child(2n+1)"));
    assert!(matches_selector(&d, items[2], "li:nth-child(3n)"));
    assert!(!matches_selector(&d, items[3], "li:nth-child(3n)"));
    assert!(matches_selector(&d, items[0], "li:nth-child(-n+3)"));
    assert!(!matches_selector(&d, items[3], "li:nth-child(-n+3)"));
}

#[test]
fn attribute_operators() {
    let d = dom(
        "<div id='a' data-x='hello world' lang='en-US' data-case='ABC'></div>\
         <div id='b' data-x='prefix-mid-suffix' lang='fr' data-case='abc'></div>\
         <div id='c'></div>",
    );
    let a = first(&d, "#a");
    let b = first(&d, "#b");
    let c = first(&d, "#c");
    assert!(matches_selector(&d, a, "[data-x='hello world']"));
    assert!(matches_selector(&d, a, "[data-x~='world']"));
    assert!(!matches_selector(&d, b, "[data-x~='world']"));
    assert!(matches_selector(&d, b, "[data-x^='prefix']"));
    assert!(matches_selector(&d, b, "[data-x$='suffix']"));
    assert!(matches_selector(&d, b, "[data-x*='mid']"));
    assert!(matches_selector(&d, a, "[lang|='en']"));
    assert!(!matches_selector(&d, b, "[lang|='en']"));
    assert!(matches_selector(&d, a, "[data-case='abc' i]"));
    assert!(!matches_selector(&d, a, "[data-case='abc']"));
    assert!(!matches_selector(&d, c, "[data-x]"));
}

#[test]
fn selector_groups_and_combinators() {
    let d = dom("<section id='s'><p class='a'>a</p><span class='a'>s</span></section>");
    let p = first(&d, "#s p.a");
    let span = first(&d, "#s span.a");
    assert!(matches_selector(&d, p, ".a, .missing"));
    assert!(matches_selector(&d, p, "section > p.a"));
    assert!(!matches_selector(&d, span, "section > p.a"));
    assert!(matches_selector(&d, span, "section > span.a"));
}

// ------------------------------------------------------------------ cascade

#[test]
fn where_has_zero_specificity() {
    let sheets = vec![parse("p.a{color:#0000ff}p:where(#x){color:#ff0000}")];
    let d = dom("<p id='x' class='a'>x</p>");
    let style = compute(&d, first(&d, "p"), &sheets, None);
    assert_eq!(style.color, 0xff00_00ff, ":where() must not add specificity");
}

#[test]
fn is_uses_most_specific_alternative() {
    let sheets = vec![parse("p.a{color:#0000ff}p:is(#x, .b){color:#ff0000}")];
    let d = dom("<p id='x' class='a'>x</p>");
    let style = compute(&d, first(&d, "p"), &sheets, None);
    assert_eq!(style.color, 0xffff_0000, ":is() takes the best argument's specificity");
}

#[test]
fn has_contributes_specificity_and_matches_in_cascade() {
    let sheets = vec![parse("div{color:#0000ff}div:has(> .label){color:#ff0000}")];
    let d = dom("<div id='card'><span class='label'>x</span><p>text</p></div><div id='plain'><p>text</p></div>");
    let card = compute(&d, first(&d, "#card"), &sheets, None);
    let plain = compute(&d, first(&d, "#plain"), &sheets, None);
    assert_eq!(card.color, 0xffff_0000);
    assert_eq!(plain.color, 0xff00_00ff);
}

#[test]
fn not_and_nth_child_apply_through_cascade() {
    let sheets = vec![parse(
        "li:not(.done){color:#ff0000}li:nth-child(3){background:#0000ff}",
    )];
    let d = dom("<ul><li class='done'>1</li><li>2</li><li>3</li><li>4</li></ul>");
    let items = all(&d, "li");
    let done = compute(&d, items[0], &sheets, None);
    let second = compute(&d, items[1], &sheets, None);
    let third = compute(&d, items[2], &sheets, None);
    assert_eq!(done.color, 0xff00_0000, "default color, rule excluded by :not()");
    assert_eq!(second.color, 0xffff_0000);
    assert_eq!(third.background, 0xff00_00ff);
}

// ------------------------------------------------------------------ at-rules

#[test]
fn media_conditions_are_recorded_on_rules() {
    let sheet = parse(
        "@media (min-width: 600px){div{color:#ff0000}}\
         @media screen and (max-width: 400px){p{color:#0000ff}}\
         div{background:#00ff00}",
    );
    assert_eq!(sheet.rules.len(), 3);
    assert_eq!(sheet.rules[0].media.as_deref(), Some("(min-width: 600px)"));
    assert_eq!(sheet.rules[1].media.as_deref(), Some("screen and (max-width: 400px)"));
    assert!(sheet.rules[2].media.is_none());
}

#[test]
fn container_conditions_are_recorded_on_rules() {
    let sheet = parse(
        "@container (min-width: 400px){.card{color:#ff0000}}\
         @media print{@container sidebar (width > 10px){.card{background:#0000ff}}}",
    );
    assert_eq!(sheet.rules.len(), 2);
    assert_eq!(sheet.rules[0].container.as_deref(), Some("(min-width: 400px)"));
    assert_eq!(sheet.rules[1].container.as_deref(), Some("sidebar (width > 10px)"));
    assert_eq!(sheet.rules[1].media.as_deref(), Some("print"));
}

#[test]
fn layer_order_overrides_specificity_and_unlayered_wins() {
    let sheets = vec![parse(
        "@layer reset, base, theme;\
         @layer reset{#x{color:#ff0000}}\
         @layer theme{div{color:#0000ff}}",
    )];
    assert_eq!(sheets[0].layer_order, vec!["reset", "base", "theme"]);
    let d = dom("<div id='x'>x</div>");
    let layered = compute(&d, first(&d, "div"), &sheets, None);
    assert_eq!(layered.color, 0xff00_00ff, "later layer wins over an id selector");

    let sheets = vec![parse("@layer a{div{color:#ff0000}}div{color:#0000ff}")];
    let unlayered = compute(&d, first(&d, "div"), &sheets, None);
    assert_eq!(unlayered.color, 0xff00_00ff, "unlayered wins over layered");
}

#[test]
fn supports_filters_rules_and_negation() {
    assert!(supports_ok("(color: red)"));
    assert!(supports_ok("(display: grid)"));
    assert!(!supports_ok("(no-such-property: value)"));
    assert!(supports_ok("not (no-such-property: value)"));
    assert!(!supports_ok("not (color: red)"));

    let sheet = parse(
        "@supports (color: red){div{color:#ff0000}}\
         @supports (not-a-property: x){div{color:#0000ff}}\
         @supports not (not-a-property: x){div{background:#00ff00}}",
    );
    assert_eq!(sheet.rules.len(), 2);
    assert_eq!(sheet.rules[0].declarations[0], ("color".to_string(), "#ff0000".to_string()));
    assert_eq!(sheet.rules[1].declarations[0], ("background".to_string(), "#00ff00".to_string()));
    assert!(sheet.rules.iter().all(|r| r.supports.is_some()));
}

#[test]
fn nested_at_rules_keep_parent_selector() {
    let sheet = parse(".card{color:#000000;@media (min-width: 400px){&:hover{color:#ff0000}}}");
    let selectors: Vec<&str> = sheet.rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(selectors.contains(&".card"), "{selectors:?}");
    assert!(selectors.contains(&".card:hover"), "{selectors:?}");
    let hovered = sheet.rules.iter().find(|r| r.selector == ".card:hover").unwrap();
    assert_eq!(hovered.media.as_deref(), Some("(min-width: 400px)"));
}

// ------------------------------------------------------------ math and color

#[test]
fn calc_clamp_min_max_units() {
    assert_eq!(eval_length("calc(100% - 2em)", 16.0, 200.0), Some(168.0));
    assert_eq!(eval_length("calc(10px + 2 * 3px)", 16.0, 100.0), Some(16.0));
    assert_eq!(eval_length("min(340px, 50%)", 16.0, 800.0), Some(340.0));
    assert_eq!(eval_length("max(100px, 40%)", 16.0, 800.0), Some(320.0));
    assert_eq!(eval_length("clamp(10px, 5%, 100px)", 16.0, 400.0), Some(20.0));
    assert_eq!(eval_length("clamp(10px, 50%, 100px)", 16.0, 400.0), Some(100.0));
    assert_eq!(eval_length("clamp(10px, 1%, 100px)", 16.0, 400.0), Some(10.0));
    assert_eq!(eval_length("calc(2rem + 1em)", 16.0, 800.0), Some(48.0));
    assert_eq!(eval_length("calc(100vw - 10vh)", 16.0, 800.0), Some(1280.0 - 72.0));
}

#[test]
fn clamp_in_font_size_cascade() {
    let sheets = vec![parse("p{font-size:clamp(12px, 2em, 20px)}")];
    let d = dom("<p>x</p>");
    let style = compute(&d, first(&d, "p"), &sheets, None);
    assert_eq!(style.font_size, 20.0);
    assert_eq!(style.display, Display::Block);

    let sheets = vec![parse("p{font-size:calc(1em + 4px)}")];
    let style = compute(&d, first(&d, "p"), &sheets, None);
    assert_eq!(style.font_size, 20.0);
}

#[test]
fn color_mix_in_srgb() {
    let mixed = parse_color("color-mix(in srgb, red 50%, blue)").expect("color-mix() must parse");
    assert_color_close(mixed, 128, 0, 128, 2);

    let quarter = parse_color("color-mix(in srgb, #ff0000 25%, #0000ff)").expect("hex mix");
    assert_color_close(quarter, 64, 0, 191, 2);
}

#[test]
fn color_mix_applies_through_cascade() {
    let sheets = vec![parse("div{color:color-mix(in srgb, red, blue)}")];
    let d = dom("<div>x</div>");
    let style = compute(&d, first(&d, "div"), &sheets, None);
    assert_color_close(style.color, 128, 0, 128, 2);
}
