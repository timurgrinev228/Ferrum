//! Characterization tests for malformed HTML handled by the tree builder.
//!
//! These pin the current recovery behaviour: implicit html wrappers, auto-closing
//! of repeated elements, rawtext handling, entity decoding and template isolation.
//! Where the builder intentionally differs from a spec-compliant browser, the
//! test documents the actual result instead of an aspirational one.

use ferrum_html::{decode_entities, parse, NodeKind};

#[test]
fn unclosed_tags_implicitly_close() {
    let dom = parse("<div id='outer'><span id='inner'>text<p>next");
    let outer = dom.by_id("outer").unwrap();
    let inner = dom.by_id("inner").unwrap();
    let p = dom.query_selector("p").unwrap();

    // An unclosed <span> stays open, so the following <p> nests inside it.
    assert_eq!(dom.text_content(inner), "textnext");
    assert_eq!(dom.parent_element(inner), Some(outer));
    assert_eq!(dom.text_content(p), "next");
    assert_eq!(dom.parent_element(p), Some(inner));
    assert_eq!(dom.children(outer).len(), 1);
    assert_eq!(dom.query_selector_all("html").len(), 1);
}

#[test]
fn repeated_paragraphs_and_list_items_close_previous() {
    let dom = parse("<p>one<p>two<ul><li>a<li>b</ul>");
    let ps = dom.query_selector_all("p");
    assert_eq!(ps.len(), 2);
    assert_eq!(dom.text_content(ps[0]), "one");
    // The <ul> opens while the second <p> is still open, so it nests there.
    assert_eq!(dom.text_content(ps[1]), "twoab");
    assert_eq!(dom.parent_element(ps[0]), dom.parent_element(ps[1]));

    let lis = dom.query_selector_all("li");
    assert_eq!(lis.len(), 2);
    assert_eq!(dom.text_content(lis[0]), "a");
    assert_eq!(dom.text_content(lis[1]), "b");
    let ul = dom.query_selector("ul").unwrap();
    assert_eq!(dom.parent_element(lis[0]), Some(ul));
    assert_eq!(dom.parent_element(lis[1]), Some(ul));
}

#[test]
fn table_stray_text_stays_inside_table() {
    // No foster parenting: misplaced text remains at the current insertion point.
    let dom = parse("<table>before<tr><td>cell</td>after</tr>outside</table>");
    let table = dom.query_selector("table").unwrap();
    let tr = dom.query_selector("tr").unwrap();
    assert_eq!(dom.parent_element(tr), Some(table));
    assert_eq!(dom.text_content(table), "beforecellafteroutside");

    let text_in_table: Vec<_> = dom.children(table)
        .iter()
        .copied()
        .filter(|&n| matches!(dom.nodes[n].kind, NodeKind::Text(_)))
        .collect();
    assert_eq!(text_in_table.len(), 2);
    assert_eq!(dom.text_content(text_in_table[0]), "before");
    assert_eq!(dom.text_content(text_in_table[1]), "outside");
    assert!(dom.children(tr).iter().copied()
        .any(|n| matches!(dom.nodes[n].kind, NodeKind::Text(_))));
    assert_eq!(dom.children(dom.root).len(), 1);
}

#[test]
fn table_cells_autoclose_and_survive_eof() {
    let dom = parse("<table><tr><td>a<td>b<td>c</tr></table>");
    let tr = dom.query_selector("tr").unwrap();
    let cells = dom.element_children(tr);
    assert_eq!(cells.len(), 3);
    assert_eq!(dom.text_content(cells[0]), "a");
    assert_eq!(dom.text_content(cells[1]), "b");
    assert_eq!(dom.text_content(cells[2]), "c");

    let dom = parse("<table><tr><td>a<td>b");
    let tr = dom.query_selector("tr").unwrap();
    let cells = dom.element_children(tr);
    assert_eq!(cells.len(), 2);
    assert_eq!(dom.text_content(cells[0]), "a");
    assert_eq!(dom.text_content(cells[1]), "b");
    assert_eq!(dom.children(dom.query_selector("table").unwrap()).len(), 1);
}

#[test]
fn select_options_autoclose() {
    let dom = parse("<select id='s'><option value='1'>One<option value='2' selected>Two<option>Three</select><p id='after'>x</p>");
    let select = dom.by_id("s").unwrap();
    let options = dom.element_children(select);
    assert_eq!(options.len(), 3);
    assert_eq!(dom.attr(options[0], "value"), Some("1"));
    assert_eq!(dom.text_content(options[0]), "One");
    assert_eq!(dom.attr(options[1], "selected"), Some(""));
    assert_eq!(dom.text_content(options[1]), "Two");
    assert_eq!(dom.text_content(options[2]), "Three");
    assert_eq!(dom.parent_element(dom.by_id("after").unwrap()), dom.parent_element(select));
}

#[test]
fn orphan_options_are_siblings() {
    let dom = parse("<option>A<option>B");
    let options = dom.query_selector_all("option");
    assert_eq!(options.len(), 2);
    assert_eq!(dom.text_content(options[0]), "A");
    assert_eq!(dom.text_content(options[1]), "B");
    assert_eq!(dom.parent_element(options[0]), dom.parent_element(options[1]));
}

#[test]
fn noscript_in_head_keeps_link_and_title() {
    let dom = parse("<html><head><noscript><link rel='stylesheet' href='x.css'></noscript><title>fallback</title></head><body><p id='p'>ok</p></body></html>");
    let noscript = dom.query_selector("noscript").unwrap();
    let link = dom.query_selector("link").unwrap();
    assert_eq!(dom.parent_element(link), Some(noscript));
    assert_eq!(dom.attr(link, "href"), Some("x.css"));
    assert_eq!(dom.title(), "fallback");
    assert_eq!(dom.text_content(dom.by_id("p").unwrap()), "ok");
}

#[test]
fn noscript_in_body_is_regular_container() {
    let dom = parse("<noscript><div id='fallback'>off</div></noscript><div id='main'>on</div>");
    let fallback = dom.by_id("fallback").unwrap();
    let main = dom.by_id("main").unwrap();
    let noscript = dom.query_selector("noscript").unwrap();
    assert_eq!(dom.tag(dom.parent_element(fallback).unwrap()), Some("noscript"));
    assert_eq!(dom.text_content(fallback), "off");
    assert_eq!(dom.text_content(main), "on");
    assert_eq!(dom.parent_element(main), dom.parent_element(noscript));
}

#[test]
fn entities_decode_in_text_and_attributes() {
    let dom = parse("<div id='e' title='a&amp;b&nbsp;c'>&lt;&gt;&quot;&mdash;&#x1F600;&bogus;</div>");
    let e = dom.by_id("e").unwrap();
    assert_eq!(dom.attr(e, "title"), Some("a&b\u{a0}c"));
    assert_eq!(dom.text_content(e), "<>\"—😀&bogus;");
    assert_eq!(decode_entities("x &copy y &amp z"), "x © y & z");
    assert_eq!(decode_entities("&#65;&#x42;&unknown;"), "AB&unknown;");
}

#[test]
fn nested_templates_keep_isolated_content() {
    let dom = parse("<template id='outer'><div id='box'><template id='inner'><span id='deep'>x</span></template></div><p id='tail'>y</p></template>");
    let outer = dom.by_id("outer").unwrap();
    let inner = dom.by_id("inner").unwrap();
    let outer_content = dom.template_content(outer).unwrap();
    let inner_content = dom.template_content(inner).unwrap();

    assert!(dom.is_fragment(outer_content));
    assert!(dom.is_fragment(inner_content));
    assert_eq!(dom.children(outer_content).len(), 2);
    assert_eq!(dom.parent_element(dom.by_id("box").unwrap()), Some(outer_content));
    assert_eq!(dom.parent_element(dom.by_id("tail").unwrap()), Some(outer_content));
    assert_eq!(dom.parent_element(dom.by_id("deep").unwrap()), Some(inner_content));
    assert!(dom.serialize(outer).contains("<span id=\"deep\">x</span>"));
}

#[test]
fn unclosed_template_keeps_collected_content() {
    let dom = parse("<template id='t'><span id='s'>x</span>");
    let t = dom.by_id("t").unwrap();
    let content = dom.template_content(t).unwrap();
    assert_eq!(dom.children(content).len(), 1);
    assert_eq!(dom.text_content(dom.by_id("s").unwrap()), "x");
    assert_eq!(dom.query_selector_all("template").len(), 1);
}

#[test]
fn script_rawtext_keeps_angle_brackets_and_entities() {
    let dom = parse("<script id='s'>var a = 1 &amp; 2 < 3;</script><p id='p'>after</p>");
    let script = dom.by_id("s").unwrap();
    assert_eq!(dom.text_content(script), "var a = 1 & 2 < 3;");
    assert_eq!(dom.text_content(dom.by_id("p").unwrap()), "after");
    assert_eq!(dom.parent_element(dom.by_id("p").unwrap()), dom.parent_element(script));
}

#[test]
fn style_rawtext_keeps_css_selectors() {
    let dom = parse("<style id='st'>.a > .b { color: red; }</style><div id='d'>x</div>");
    let style = dom.by_id("st").unwrap();
    assert_eq!(dom.text_content(style), ".a > .b { color: red; }");
    assert_eq!(dom.text_content(dom.by_id("d").unwrap()), "x");
    assert_eq!(dom.parent_element(dom.by_id("d").unwrap()), dom.parent_element(style));
}

#[test]
fn unclosed_script_consumes_trailing_markup_as_text() {
    let dom = parse("<script id='s'>var a = 1;<div id='lost'>x</div>");
    assert_eq!(dom.text_content(dom.by_id("s").unwrap()), "var a = 1;x");
    assert!(dom.by_id("lost").is_none());
    assert_eq!(dom.query_selector_all("div").len(), 0);
}

#[test]
fn stray_end_tags_are_ignored() {
    let dom = parse("</div><p id='p'>x</p></span></html>");
    assert_eq!(dom.query_selector_all("p").len(), 1);
    assert_eq!(dom.query_selector_all("html").len(), 1);
    assert_eq!(dom.text_content(dom.by_id("p").unwrap()), "x");
}

#[test]
fn misnested_inline_tags_are_reopened() {
    let dom = parse("<p id='p'><b>a<i id='i1'>b</b>c</i>d</p>");
    let p = dom.by_id("p").unwrap();
    assert_eq!(dom.text_content(p), "abcd");
    assert_eq!(dom.query_selector_all("i").len(), 2);
    assert_eq!(dom.query_selector_all("b").len(), 1);
}

#[test]
fn unquoted_attributes_and_self_closing_unknown_tag() {
    let dom = parse("<div id=plain data-x=1 disabled class=\"a b\" class='c'></div><span/>tail");
    let div = dom.by_id("plain").unwrap();
    assert_eq!(dom.attr(div, "data-x"), Some("1"));
    assert_eq!(dom.attr(div, "disabled"), Some(""));
    assert_eq!(dom.attr(div, "class"), Some("a b"));
    let span = dom.query_selector("span").unwrap();
    assert!(dom.children(span).is_empty());
    assert_eq!(dom.query_selector_all("span").len(), 1);
    let tail = dom.children(dom.parent_element(span).unwrap()).iter().copied()
        .find(|&n| matches!(dom.nodes[n].kind, NodeKind::Text(_)))
        .unwrap();
    assert_eq!(dom.text_content(tail), "tail");
}
