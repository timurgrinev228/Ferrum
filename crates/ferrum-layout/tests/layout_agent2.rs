//! Agent2 layout regression suite: 2000-node release benchmark plus
//! flex / grid / table / float / absolute positioning checks.

use ferrum_css::Stylesheet;
use ferrum_html::{Dom, NodeId};
use ferrum_layout::{Box, Layout, layout};

fn sheets(css: &str) -> Vec<Stylesheet> {
    vec![ferrum_css::parse(css)]
}

fn child_boxes<'a>(l: &'a Layout, dom: &Dom, tag: &str, class: Option<&str>) -> Vec<&'a Box> {
    l.boxes.iter().filter(|b| b.node.is_some_and(|n| {
        dom.tag(n) == Some(tag) && dom.attr(n, "class") == class
    })).collect()
}

#[test]
fn bench_2000_nodes_release_under_one_second() {
    if cfg!(debug_assertions) { return; }
    let mut html = String::from(
        "<html><head><style>.row{padding:4px;color:#333}</style></head><body>",
    );
    for i in 0..2000 {
        html.push_str(&format!("<div class='row'>item {i} text</div>"));
    }
    html.push_str("</body></html>");

    let dom = ferrum_html::parse(&html);
    let start = std::time::Instant::now();
    let l = layout(&dom, &[], 1200.0);
    let elapsed = start.elapsed();
    eprintln!("LAYOUT2000 {elapsed:?}");

    assert!(l.boxes.len() >= 2000, "large DOM lost boxes: {}", l.boxes.len());
    assert!(l.runs.len() >= 2000, "large DOM lost text runs: {}", l.runs.len());
    assert!(elapsed.as_secs_f64() < 1.0, "release layout too slow: {elapsed:?}");
}

#[test]
fn flex_row_and_column_alignment() {
    let style = sheets(
        ".row{display:flex;justify-content:space-between;gap:12px}\
         .row div{width:40px;height:20px}\
         .col{display:flex;flex-direction:column;align-items:center;gap:8px}\
         .col div{height:18px}",
    );
    let dom = ferrum_html::parse(
        "<html><body>\
         <div class='row'><div>a</div><div>b</div><div>c</div></div>\
         <div class='col'><div style='width:40px'>a</div><div style='width:80px'>b</div></div>\
         </body></html>",
    );
    let l = layout(&dom, &style, 500.0);

    let row_items: Vec<&Box> = l.boxes.iter().filter(|b| b.node.is_some_and(|n| {
        dom.tag(n) == Some("div") && dom.attr(n, "class").is_none()
            && dom.text_content(n).len() == 1
    })).collect();
    assert_eq!(row_items.len(), 5, "flex children missing");
    assert!(row_items[0].x < row_items[1].x && row_items[1].x < row_items[2].x);
    assert!(row_items[1].x - row_items[0].x > 40.0, "row gap ignored");
    assert!(row_items[0].y == row_items[1].y && row_items[1].y == row_items[2].y);

    let col_items = &row_items[3..];
    assert!(col_items[0].y < col_items[1].y, "column direction ignored");
    for item in col_items {
        let expected = 8.0 + (500.0 - item.width) * 0.5;
        assert!((item.x - expected).abs() < 1.0, "align-items:center failed: {}", item.x);
    }
}

#[test]
fn grid_wraps_to_next_row() {
    let style = sheets(
        ".grid{display:grid;grid-template-columns:repeat(3, 60px);gap:10px}\
         .grid div{height:20px}",
    );
    let dom = ferrum_html::parse(
        "<html><body><div class='grid'><div>a</div><div>b</div><div>c</div><div>d</div></div></body></html>",
    );
    let l = layout(&dom, &style, 500.0);
    let items = child_boxes(&l, &dom, "div", None);
    assert_eq!(items.len(), 4);
    assert!(items[0].x < items[1].x && items[1].x < items[2].x);
    assert!(items[3].y > items[0].y && items[3].x == items[0].x,
        "grid must wrap the fourth item to a new row");
    assert!(items.iter().all(|b| (b.width - 60.0).abs() < 0.1),
        "grid column width ignored");
}

#[test]
fn table_cells_form_rows_and_columns() {
    let dom = ferrum_html::parse(
        "<html><body><table style='width:400px;border-collapse:collapse'>\
         <thead><tr><th>name</th><th>age</th></tr></thead>\
         <tbody><tr><td>batya</td><td>42</td></tr><tr><td>spinach</td><td>3</td></tr></tbody>\
         </table></body></html>",
    );
    let l = layout(&dom, &[], 500.0);
    let cells: Vec<&Box> = l.boxes.iter().filter(|b| {
        b.node.is_some_and(|n| matches!(dom.tag(n), Some("th" | "td")))
    }).collect();
    assert_eq!(cells.len(), 6);
    assert!(cells[0].x < cells[1].x, "header columns out of order");
    assert!(cells[2].y > cells[0].y, "header and body rows overlap");
    assert!(cells[4].y > cells[2].y, "body rows overlap");
    assert!((cells[0].x - cells[2].x).abs() < 1.0
        && (cells[2].x - cells[4].x).abs() < 1.0, "columns do not line up");
    assert!((cells[1].x - cells[3].x).abs() < 1.0
        && (cells[3].x - cells[5].x).abs() < 1.0, "second column does not line up");
}

#[test]
fn float_left_shifts_following_text() {
    let dom = ferrum_html::parse(
        "<html><body><div style='float:left;width:60px;height:40px;background:#ff0000'>float</div>\
         <div>текст который должен обтекать поплавок и идти правее</div></body></html>",
    );
    let l = layout(&dom, &[], 400.0);
    let run = l.runs.iter().find(|r| r.text.contains("текст")).expect("following text run");
    assert!(run.x > 60.0, "text did not wrap around float: x={}", run.x);
    let floated = l.boxes.iter().find(|b| b.node.is_some_and(|n| {
        dom.tag(n) == Some("div") && dom.attr(n, "style").is_some_and(|s| s.contains("float:left"))
    })).expect("float box");
    assert_eq!(floated.x, 8.0);
    assert_eq!((floated.width, floated.height), (60.0, 40.0));
}

#[test]
fn absolute_position_uses_nearest_positioned_ancestor() {
    let dom = ferrum_html::parse(
        "<html><body><div style='position:relative;width:200px;height:100px'>\
         <div style='position:absolute;right:10px;top:10px;width:40px'>right</div>\
         </div></body></html>",
    );
    let l = layout(&dom, &[], 400.0);
    let anchor: NodeId = l.boxes.iter().find_map(|b| {
        b.node.filter(|n| dom.attr(*n, "style").is_some_and(|s| s.contains("position:relative")))
    }).expect("positioned ancestor");
    let parent = l.boxes.iter().find(|b| b.node == Some(anchor)).expect("ancestor box");
    let inner = l.boxes.iter().find(|b| b.node.is_some_and(|n| {
        dom.attr(n, "style").is_some_and(|s| s.contains("position:absolute"))
    })).expect("absolute box");
    let expected_x = parent.x + parent.width - 10.0 - inner.width;
    let expected_y = parent.y + 10.0;
    assert!((inner.x - expected_x).abs() < 1.0,
        "right offset failed: {} vs {}", inner.x, expected_x);
    assert!((inner.y - expected_y).abs() < 1.0,
        "top offset failed: {} vs {}", inner.y, expected_y);
}
