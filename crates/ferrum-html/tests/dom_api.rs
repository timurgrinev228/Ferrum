use ferrum_html::{decode_entities, parse, NodeKind};

#[test]
fn sibling_and_hierarchy_api() {
    let dom = parse("<html><body><div id='a'><span id='b'></span><i id='c'></i></div><p id='d'></p></body></html>");
    let a = dom.by_id("a").unwrap();
    let b = dom.by_id("b").unwrap();
    let c = dom.by_id("c").unwrap();
    let d = dom.by_id("d").unwrap();
    assert_eq!(dom.first_element_child(a), Some(b));
    assert_eq!(dom.last_element_child(a), Some(c));
    assert_eq!(dom.next_element_sibling(b), Some(c));
    assert_eq!(dom.previous_element_sibling(c), Some(b));
    assert_eq!(dom.parent_element(b), Some(a));
    let body = dom.parent_element(a).unwrap();
    assert!(dom.is_ancestor(body, a));
    assert!(!dom.is_ancestor(a, d));
    assert_eq!(dom.closest(b, "div"), Some(a));
    assert!(dom.matches(b, "span#b"));
}

#[test]
fn insertion_replacement_clone_and_fragment() {
    let mut dom = parse("<html><body><div id='a'><span id='b'></span></div></body></html>");
    let a = dom.by_id("a").unwrap();
    let b = dom.by_id("b").unwrap();
    let frag = dom.create_fragment(0);
    let x = dom.add(NodeKind::Element { tag: "em".into(), attrs: vec![] }, frag);
    let y = dom.add(NodeKind::Element { tag: "strong".into(), attrs: vec![] }, frag);
    dom.insert_before(a, x, Some(b));
    assert_eq!(dom.children(a), vec![x, b]);
    assert_eq!(dom.children(frag).len(), 1);
    dom.replace_child(a, y, b);
    assert_eq!(dom.children(a), vec![x, y]);
    let copy = dom.clone_node(y, a, true);
    assert_eq!(dom.tag(copy), Some("strong"));
    assert_ne!(copy, y);
}

#[test]
fn dataset_classes_and_namespaces() {
    let mut dom = parse("<html><body><div id='a' class='x y' data-user-id='7' data-x='1'></div></body></html>");
    let a = dom.by_id("a").unwrap();
    let data = dom.dataset(a);
    assert_eq!(data.get("userId").map(String::as_str), Some("7"));
    assert_eq!(data.get("x").map(String::as_str), Some("1"));
    assert_eq!(dom.get_elements_by_class_name("y"), vec![a]);
    assert_eq!(dom.get_elements_by_tag_name("DIV"), vec![a]);
    dom.set_attribute_ns(a, "xlink", "href", "#x");
    assert_eq!(dom.attr(a, "xlink:href"), Some("#x"));
}

#[test]
fn template_content_is_isolated_and_entity_names_expand() {
    let dom = parse("<html><body><template id='t'><div id='inside'>hi</div></template><p>&alpha;&hellip;&euro;&copy; &notanentity;</p></body></html>");
    let t = dom.by_id("t").unwrap();
    let content = dom.template_content(t).unwrap();
    assert!(dom.is_fragment(content));
    assert_eq!(dom.attr(content, "style"), Some("display:none"));
    let markup = dom.serialize(t);
    assert!(markup.starts_with("<template"));
    assert!(markup.contains("<div id=\"inside\">hi</div>"));
    let p = dom.query_selector("p").unwrap();
    assert_eq!(dom.text_content(p), "α…€© &notanentity;");
}

#[test]
fn mismatched_inline_tags_are_reopened() {
    let dom = parse("<html><body><p><b><i>one</b>two</i></p></body></html>");
    let p = dom.query_selector("p").unwrap();
    assert_eq!(dom.text_content(p), "onetwo");
    assert!(dom.query_selector_all("i").len() >= 2);
}

#[test]
fn advanced_selectors() {
    let dom = parse("<html><body><ul><li class='a b' id='one'>1</li><li class='c' id='two'>2</li><li id='three'>3</li></ul><a href='https://x/y'></a></body></html>");
    let ids = |selector: &str| dom.query_selector_all(selector);
    assert_eq!(ids("li:first-child")[0], dom.by_id("one").unwrap());
    assert_eq!(ids("li:last-child")[0], dom.by_id("three").unwrap());
    assert_eq!(ids("li:nth-child(2)")[0], dom.by_id("two").unwrap());
    assert_eq!(ids("li:nth-child(odd)").len(), 2);
    assert_eq!(ids("li:not(.a)").len(), 2);
    assert_eq!(ids("li[class~='b']").len(), 1);
    assert_eq!(ids("a[href^='https']").len(), 1);
    assert_eq!(ids("a[href$='/y']").len(), 1);
    assert_eq!(ids("a[href*='x']").len(), 1);
    assert_eq!(ids("li:empty").len(), 0);
}

#[test]
fn entities_without_semicolon_decode() {
    assert_eq!(decode_entities("a&amp;b&lt;c&nbsp;d"), "a&b<c\u{a0}d");
    assert_eq!(decode_entities("&#x1F600; &#65;"), "😀 A");
}


#[test]
fn table_stray_markup_stays_at_insertion_point() {
    let dom = parse("<html><body><table><div id='stray'>x</div><tr><td>ok</td></tr></table></body></html>");
    let table = dom.query_selector("table").unwrap();
    let stray = dom.by_id("stray").unwrap();
    assert_eq!(dom.nodes[stray].parent, Some(table));
    assert_eq!(dom.text_content(stray), "x");
    assert_eq!(dom.text_content(dom.query_selector("td").unwrap()), "ok");
}

#[test]
fn select_option_and_noscript() {
    let dom = parse("<html><body><select id='s'><option value='a'>A<option value='b'>B</select><noscript id='n'>fallback</noscript></body></html>");
    let select = dom.by_id("s").unwrap();
    assert_eq!(dom.get_elements_by_tag_name("option").len(), 2);
    assert_eq!(dom.attr(dom.get_elements_by_tag_name("option")[1], "value"), Some("b"));
    assert!(dom.query_selector_all("option").iter().all(|&id| dom.is_ancestor(select, id)));
    let noscript = dom.by_id("n").unwrap();
    assert_eq!(dom.text_content(noscript), "fallback");
}

#[test]
fn more_named_entities() {
    assert_eq!(decode_entities("&AElig;&eacute;&szlig;&OElig;&oelig;&Scaron;"), "ÆéßŒœŠ");
    assert_eq!(decode_entities("&copy &reg;"), "© ®");
}
