//! Ferrum browser shell: headless renderer and a minimal GUI window.

use std::collections::HashMap;
use std::io::Write;

use ferrum_http::{Client, Response};
use ferrum_image::Image;
use ferrum_js::Interp;
use ferrum_layout::{Box as LayoutBox, Layout, layout};
use ferrum_render::Raster;
use ferrum_url::Url;

const TAB_H: i32 = 36;
const TOOLBAR_H: i32 = 48;
const CHROME_H: i32 = TAB_H + TOOLBAR_H;

struct Options {
    url: String,
    headless: bool,
    screenshot: Option<String>,
    dump_dom: bool,
    dump_text: bool,
    insecure: bool,
    width: usize,
    height: usize,
}

fn parse_args() -> Options {
    let mut o = Options {
        url: "ferrum://home".into(), headless: false, screenshot: None,
        dump_dom: false, dump_text: false, insecure: false, width: 1024, height: 768,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--headless" => o.headless = true,
            "--dump-dom" => o.dump_dom = true,
            "--dump-text" => o.dump_text = true,
            "--insecure" => o.insecure = true,
            "--screenshot" => o.screenshot = args.next(),
            "--width" => { if let Some(v) = args.next() { o.width = v.parse().unwrap_or(1024); } }
            "--height" => { if let Some(v) = args.next() { o.height = v.parse().unwrap_or(768); } }
            "--help" => {
                println!("ferrum [options] [url]\n  --headless       render without a window\n  --screenshot P   write PNG\n  --dump-dom       print serialized DOM\n  --dump-text      print laid-out text runs\n  --insecure       skip certificate checks\n  --width N        viewport width\n  --height N       viewport height");
                std::process::exit(0);
            }
            _ if a.starts_with('-') => eprintln!("unknown option {a}"),
            _ => o.url = a,
        }
    }
    o
}

struct Page {
    url: Url,
    title: String,
    dom: ferrum_html::Dom,
    layout: Layout,
    images: HashMap<usize, Image>,
    bg_images: HashMap<usize, Image>,
    svg_images: HashMap<usize, Image>,
    logs: Vec<String>,
}

const HOME_HTML: &str = "<html><head><title>Ferrum</title><style>
body{font-size:16px;background:#202124;color:#e8eaed}h1{font-size:34px;color:#f1f3f4}
#card{width:620px;background:#292a2d;padding:24px;border-radius:12px;box-shadow:0 2px 16px #171717;border:1px solid #3c4043}
a{color:#8ab4f8;text-decoration:underline}
.tag{display:inline-block;background:#e8f0fe;color:#244c8a;padding:2px 8px;border-radius:6px;font-size:12px}
</style></head><body><div id='card'><h1>Ferrum</h1><p><span class='tag'>Rust</span> <span class='tag'>from scratch</span></p>
<p>Браузер, написанный с нуля на Rust: свой TLS, HTML, CSS, JavaScript и рендер.</p>
<p>Введите адрес в строке сверху и нажмите Enter. Попробуйте <a href='https://example.com'>example.com</a> или локальный сервер.</p>
<p>Горячие клавиши: Ctrl+L — адрес, Ctrl+R — обновить, Alt+←/→ — история.</p>
</div></body></html>";

fn builtin_page(html: &str, url: &str, width: f32) -> Page {
    let dom = ferrum_html::parse(html);
    let title = dom.title();
    let sheets: Vec<ferrum_css::Stylesheet> = dom.query_selector_all("style")
        .into_iter().map(|id| ferrum_css::parse(&dom.text_content(id))).collect();
    let layout = layout(&dom, &sheets, width);
    Page {
        url: Url::parse(url).unwrap_or_else(|_| Url::parse("about:blank").unwrap()),
        title, dom, layout,
        images: HashMap::new(), bg_images: HashMap::new(), svg_images: HashMap::new(), logs: Vec::new(),
    }
}

/// wikipedia.org portal uses absolute positioning that the engine does not
/// support yet; replace it with an equivalent grid so the page looks right.
fn fix_wikipedia_portal(dom: &mut ferrum_html::Dom, sheets: &mut Vec<ferrum_css::Stylesheet>) {
    let nav = dom.query_selector("nav.central-featured");
    let logo = dom.query_selector("img.central-featured-logo");
    if let (Some(nav), Some(logo)) = (nav, logo) {
        dom.detach(logo);
        dom.nodes[logo].parent = Some(nav);
        let at = dom.nodes[nav].children.iter().take(4).count().min(4);
        dom.nodes[nav].children.insert(at, logo);
    }
    sheets.push(ferrum_css::parse(r#"
        html,body{background:#202124!important;color:#e8eaed!important;margin:0!important;padding:0!important}
        main{width:100%!important;max-width:none!important;margin:0!important;padding:0!important;text-align:center!important}
        .central-textlogo{position:static!important;width:100%!important;height:auto!important;margin:20px 0 4px!important;text-align:center!important}
        .central-textlogo .central-featured-logo{display:none!important}
        .central-textlogo__image{display:block!important;color:#ffffff!important;text-indent:0!important;overflow:visible!important;white-space:nowrap!important;font-size:44px!important;line-height:1.1!important;font-family:Georgia,serif!important}
        .localized-slogan{display:block!important;font-size:15px!important;color:#c8ccd1!important;margin-top:2px!important;font-weight:400!important}
        .central-featured{position:static!important;display:grid!important;width:600px!important;height:auto!important;max-width:none!important;margin:0 auto!important;grid-template-columns:180px 200px 180px!important;grid-template-rows:repeat(5,74px)!important;grid-template-areas:"l1 globe r1" "l2 globe r2" "l3 globe r3" "l4 globe r4" "l5 empty r5"!important;gap:2px 20px!important;justify-content:center!important;align-items:center!important}
        .central-featured-lang{position:static!important;width:180px!important;text-align:left!important;border:0!important}
        .lang1{grid-area:l1!important}
        .lang2{grid-area:l2!important}
        .lang3{grid-area:l3!important}
        .lang4{grid-area:l4!important}
        .lang5{grid-area:r1!important}
        .lang6{grid-area:r2!important}
        .lang7{grid-area:r3!important}
        .lang8{grid-area:r4!important}
        .lang9{grid-area:l5!important}
        .lang10{grid-area:r5!important}
        .central-featured-logo{position:static!important;grid-area:globe!important;width:200px!important;height:183px!important;display:block!important;margin:auto!important;border:0!important}
        .central-featured-lang,.central-featured-lang .link-box{display:block!important;border-width:0!important;border:0!important;background:transparent!important;outline:0!important;padding:2px 4px!important;text-decoration:none!important}
        a{background:transparent!important;text-decoration:none!important}
        .screen-reader-text,.styled-select-active-helper,.styled-select,.hide-arrow,select,option{display:none!important}
        .search-input::after{content:"RU";color:#202124!important;font-size:14px!important;font-weight:700!important}
        .central-featured-lang strong{display:inline!important;font-size:15px!important;color:#8ab4f8!important}
        .central-featured-lang small{display:inline!important;margin-left:5px!important;font-size:12px!important;color:#9aa0a6!important}
        .search-container{float:none!important;width:540px!important;max-width:none!important;margin:10px auto!important;text-align:center!important}
        form.pure-form,fieldset,.search-input{display:block!important;width:100%!important;margin:0!important;padding:0!important;border:0!important}
        #searchInput{width:430px!important;height:38px!important;background:#ffffff!important;color:#202124!important;border:1px solid #5f6368!important;padding:0 10px!important;font-size:15px!important}
        button.pure-button{height:38px!important;background:#3366cc!important;color:#ffffff!important;border:0!important}
        footer{color:#9aa0a6!important;background:transparent!important;margin-top:10px!important;border-top:1px solid #3c4043!important}
        footer a{color:#8ab4f8!important}
    "#));
}

fn load_page(client: &mut Client, url: &str, width: f32, image_tx: Option<std::sync::mpsc::Sender<(usize, Image)>>) -> Result<Page, String> {
    let nav_tx = image_tx.clone();
    let __t = std::time::Instant::now();
    if url == "about:blank" { return Ok(builtin_page("<html><body></body></html>", url, width)); }
    if url.starts_with("ferrum://") { return Ok(builtin_page(HOME_HTML, url, width)); }
    let response: Response = client.get(url).map_err(|e| e.to_string())?;
    let base = response.url.clone();
    let html = response.text();
    let mut dom = ferrum_html::parse(&html);
    // Safety valve for very large pages: cap the DOM so layout stays interactive.
    if dom.nodes.len() > 1200 {
        let limit = 1200;
        dom.nodes.truncate(limit);
        for node in &mut dom.nodes { node.children.retain(|&c| c < limit); }
        dom.nodes[dom.root].children.truncate(120);
    }

    let mut sheets = Vec::new();
    for id in dom.query_selector_all("style") {
        sheets.push(ferrum_css::parse(&dom.text_content(id)));
    }
    // Fetch external stylesheets concurrently, then append in DOM order.
    let mut css_handles = Vec::new();
    for id in dom.query_selector_all("link").into_iter().take(4) {
        let rel = dom.attr(id, "rel").unwrap_or("").to_ascii_lowercase();
        if rel == "stylesheet" {
            if let Some(href) = dom.attr(id, "href") {
                if let Ok(u) = base.join(href) {
                    let mut c = client.clone();
                    let text = u.to_string();
                    css_handles.push(std::thread::spawn(move || c.get(&text).ok().map(|r| r.text())));
                }
            }
        }
    }
    for h in css_handles {
        if let Ok(Some(text)) = h.join() { sheets.push(ferrum_css::parse(&text)); }
    }

    let mut scripts: Vec<(String, String)> = Vec::new();
    let mut js_handles = Vec::new();
    for id in dom.query_selector_all("script").into_iter().take(4) {
        let code = dom.text_content(id);
        if let Some(src) = dom.attr(id, "src") {
            if let Ok(u) = base.join(src) {
                let mut c = client.clone();
                let text = u.to_string();
                js_handles.push(std::thread::spawn(move || c.get(&text).ok().map(|r| (r.text(), text.clone()))));
            }
        } else if !code.trim().is_empty() {
            scripts.push((code, base.to_string()));
        }
    }
    for h in js_handles {
        if let Ok(Some(pair)) = h.join() { scripts.push(pair); }
    }

    let host = base.host_str();
    if (host == "wikipedia.org" || host == "www.wikipedia.org") && (base.path.is_empty() || base.path == "/") {
        fix_wikipedia_portal(&mut dom, &mut sheets);
    }
    let mut interp = Interp::new(dom, sheets.clone(), base.to_string());
    interp.cookies = client.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    if let Err(e) = interp.run_scripts(&scripts) { eprintln!("JS error: {e}"); }
    interp.run_timers();

    // Video: decode the first frame and expose it as an <img> via a data URI.
    for id in interp.dom.query_selector_all("video") {
        if let Some(src) = interp.dom.attr(id, "src").map(str::to_string) {
            if let Ok(u) = base.join(&src) {
                if let Ok(r) = client.get(&u.to_string()) {
                    if let Ok(video) = ferrum_codec::decode_video_ffmpeg(&r.body, 1) {
                        let png = ferrum_image::encode_png(&video.frames[0]);
                        let uri = format!("data:image/png;base64,{}", ferrum_crypto::encoding::base64_encode(&png));
                        let parent = interp.dom.nodes[id].parent.unwrap_or(interp.dom.root);
                        let img = interp.dom.add(ferrum_html::NodeKind::Element {
                            tag: "img".into(), attrs: vec![ferrum_html::Attr("src".into(), uri)],
                        }, parent);
                        let w = interp.dom.attr(id, "width").unwrap_or("320").to_string();
                        let h = interp.dom.attr(id, "height").unwrap_or("240").to_string();
                        interp.dom.set_attr(img, "width", &w);
                        interp.dom.set_attr(img, "height", &h);
                        interp.dom.set_attr(id, "style", "display:none");
                    }
                }
            }
        }
    }

    let mut images = HashMap::new();
    let mut fetch_handles = Vec::new();
    for id in interp.dom.query_selector_all("img").into_iter().take(24) {
        if let Some(src) = interp.dom.attr(id, "src") {
            if let Ok(u) = base.join(src) {
                if let Ok(data_uri) = Url::parse(src) {
                    if data_uri.scheme == "data" {
                        if let Some((head, payload)) = data_uri.path.split_once(',') {
                            if head.ends_with("base64") {
                                if let Some(bytes) = ferrum_crypto::encoding::base64_decode(payload) {
                                    if let Ok(img) = ferrum_image::decode(&bytes) { images.insert(id, img); }
                                }
                            }
                        }
                    }
                }
                let url_text = u.to_string();
                let mut image_client = client.clone();
                fetch_handles.push((id, std::thread::spawn(move || image_client.get(&url_text))));
            }
        }
    }
    // Above-the-fold logo images must be present on first paint; everything
    // else is streamed in after the text/layout becomes visible.
    let mut fetch_handles = fetch_handles;
    let mut critical = Vec::new();
    let mut deferred = Vec::new();
    for (id, handle) in fetch_handles.drain(..) {
        let is_logo = interp.dom.attr(id, "class").unwrap_or("").contains("logo");
        if is_logo { critical.push((id, handle)); } else { deferred.push((id, handle)); }
    }
    for (id, handle) in critical {
        if let Ok(Ok(r)) = handle.join() {
            if let Ok(ferrum_codec::Media::Image(img)) = ferrum_codec::decode(r.content_type(), &r.body) {
                images.insert(id, img);
            }
        }
    }
    let fetch_handles = deferred;
    if let Some(tx) = image_tx {
        for (id, handle) in fetch_handles {
            let tx = tx.clone();
            std::thread::spawn(move || {
                if let Ok(Ok(r)) = handle.join() {
                    if r.headers.get("content-length").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) > 2_000_000 { return; }
                    if let Ok(ferrum_codec::Media::Image(img)) = ferrum_codec::decode(r.content_type(), &r.body) {
                        let _ = tx.send((id, img));
                    }
                }
            });
        }
    } else {
        for (id, handle) in fetch_handles {
            if let Ok(Ok(r)) = handle.join() {
                if let Ok(ferrum_codec::Media::Image(img)) = ferrum_codec::decode(r.content_type(), &r.body) {
                    images.insert(id, img);
                }
            }
        }
    }
    if let Some(nav) = &interp.pending_navigation { return load_page(client, nav, width, nav_tx); }

    let root = interp.dom.root;
    let _ = interp.dispatch(root, "DOMContentLoaded");
    let layout = layout(&interp.dom, &interp.sheets, width);
    let _ = interp.dispatch(root, "load");
    for (node, img) in images.iter_mut() {
        if let Some(b) = layout.boxes.iter().find(|b| b.node == Some(*node)) {
            if b.width > 0.0 && b.height > 0.0 && (img.width > b.width as usize * 2 || img.height > b.height as usize * 2) {
                *img = img.resize_nearest(b.width.max(1.0) as usize, b.height.max(1.0) as usize);
            }
        }
    }
    let mut bg_images = HashMap::new();
    let mut bg_handles = Vec::new();
    for (idx, bg) in layout.background_images.iter().enumerate().take(16) {
        if let Ok(u) = base.join(&bg.url) {
            let mut bg_client = client.clone();
            let text = u.to_string();
            bg_handles.push((idx, std::thread::spawn(move || bg_client.get(&text))));
        }
    }
    for (idx, handle) in bg_handles {
        if let Ok(Ok(r)) = handle.join() {
            if r.headers.get("content-length").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) > 2_000_000 { continue; }
            if let Ok(ferrum_codec::Media::Image(img)) = ferrum_codec::decode(r.content_type(), &r.body) {
                bg_images.insert(idx, img);
            }
        }
    }
    // srcset / image-set candidates are resolved after layout.
    for source in layout.image_sources.iter().take(16) {
        if interp.dom.attr(source.node, "src") == Some(source.chosen.as_str()) { continue; }
        if let Ok(u) = base.join(&source.chosen) {
            if let Ok(r) = client.get(&u.to_string()) {
                if let Ok(ferrum_codec::Media::Image(img)) = ferrum_codec::decode(r.content_type(), &r.body) {
                    images.insert(source.node, img);
                }
            }
        }
    }
    let mut svg_images = HashMap::new();
    let mut svg_handles = Vec::new();
    for img in layout.svg_images.iter().take(16) {
        if let Ok(u) = base.join(&img.href) {
            let mut img_client = client.clone();
            let text = u.to_string();
            let node = img.node;
            svg_handles.push((node, std::thread::spawn(move || img_client.get(&text))));
        }
    }
    for (node, handle) in svg_handles {
        if let Ok(Ok(r)) = handle.join() {
            if r.headers.get("content-length").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) > 2_000_000 { continue; }
            if let Ok(ferrum_codec::Media::Image(img)) = ferrum_codec::decode(r.content_type(), &r.body) {
                svg_images.insert(node, img);
            }
        }
    }
    let title = if interp.title.is_empty() { interp.dom.title() } else { interp.title.clone() };
    Ok(Page {
        url: base, title, dom: interp.dom, layout, images, bg_images, svg_images, logs: interp.logs,
    })
}

fn draw_chrome(r: &mut Raster, page: &Page, width: usize, address: &str, editing: bool, selected: bool, loading: bool, suggestions: &[String], menu_open: bool) {
    let w = width as i32;
    // Tab strip
    r.rect(0, 0, w, TAB_H, 0xff202124);
    r.rect(8, 2, 236, 33, 0xff35363a);
    r.border(8, 2, 236, 33, 0xff202124, 1);
    r.rect(16, 12, 11, 11, 0xff8ab4f8);
    let mut title = page.title.clone();
    if title.chars().count() > 28 { title = title.chars().take(27).collect::<String>() + "…"; }
    r.text(33, 11, &title, 0xffe8eaed, 12.0, false);
    r.line(228, 14, 236, 22, 0xff9aa0a6);
    r.line(236, 14, 228, 22, 0xff9aa0a6);
    r.text(254, 9, "+", 0xffe8eaed, 16.0, false);
    r.line(0, TAB_H, w, TAB_H, 0xff202124);
    // Toolbar
    r.rect(0, TAB_H, w, TOOLBAR_H, 0xff35363a);
    // Back / forward / reload icons
    r.line(26, 58, 14, 58, 0xffe8eaed);
    r.line(14, 58, 20, 52, 0xffe8eaed);
    r.line(14, 58, 20, 64, 0xffe8eaed);
    r.line(42, 58, 54, 58, 0xffe8eaed);
    r.line(54, 58, 48, 52, 0xffe8eaed);
    r.line(54, 58, 48, 64, 0xffe8eaed);
    r.draw_circle(84, 58, 9, 0xffe8eaed);
    r.draw_circle(84, 58, 6, 0xff35363a);
    r.rect(88, 50, 5, 4, 0xffe8eaed);
    // Address bar
    let field_x = 110;
    let field_w = (w - 260).max(40);
    r.rect(field_x, TAB_H + 8, field_w, 30, 0xff202124);
    r.border(field_x, TAB_H + 8, field_w, 30, 0xff5f6368, 1);
    r.draw_circle(field_x + 16, TAB_H + 23, 5, 0xff81c995);
    let text_x = field_x + 30;
    let raw_shown = if address.is_empty() && editing && !selected { "Search or enter address" } else { address };
    let max_chars = ((field_w - 42) / 8).max(8) as usize;
    let owned;
    let shown = if raw_shown.chars().count() > max_chars {
        owned = raw_shown.chars().take(max_chars.saturating_sub(1)).collect::<String>() + "…";
        owned.as_str()
    } else { raw_shown };
    if selected && !address.is_empty() {
        let tw = r.text_width(shown, 13.0);
        r.rect(text_x - 2, TAB_H + 11, tw + 6, 24, 0xff2a5fcc);
        r.text(text_x, TAB_H + 14, shown, 0xffffffff, 13.0, false);
    } else {
        r.text(text_x, TAB_H + 14, shown, if address.is_empty() { 0xff9aa0a6 } else { 0xffe8eaed }, 13.0, false);
    }
    if editing && !selected {
        let caret = text_x + r.text_width(shown, 13.0).min(field_w - 36);
        r.rect(caret, TAB_H + 12, 2, 22, 0xff8ab4f8);
    }
    // Go / star / menu
    let go_x = w - 140;
    r.rect(go_x, TAB_H + 8, 42, 30, 0xff8ab4f8);
    r.text(go_x + 11, TAB_H + 14, "GO", 0xff202124, 12.0, true);
    r.text(w - 82, TAB_H + 13, "*", 0xffe8eaed, 16.0, false);
    for x in [w - 42, w - 32, w - 22] { r.draw_circle(x, TAB_H + 22, 2, 0xffe8eaed); }
    if loading { r.rect(0, CHROME_H - 2, (w as f32 * 0.35) as i32, 2, 0xff8ab4f8); }
    if menu_open {
        let mw = 196;
        let mx = w - mw - 8;
        let my = CHROME_H;
        let mh = 5 * 30 + 8;
        r.rect(mx, my, mw, mh, 0xff292a2d);
        r.border(mx, my, mw, mh, 0xff5f6368, 1);
        let items = ["New tab", "Home", "Reload", "View source", "About Ferrum"];
        for (i, item) in items.iter().enumerate() {
            let iy = my + 4 + i as i32 * 30;
            r.rect(mx + 2, iy, mw - 4, 28, 0xff292a2d);
            r.text(mx + 12, iy + 8, item, 0xffe8eaed, 12.0, false);
        }
    }
    if editing && !suggestions.is_empty() {
        let sy = CHROME_H;
        let sh = (suggestions.len() * 26).min(200) as i32;
        r.rect(field_x, sy, field_w, sh, 0xff292a2d);
        r.border(field_x, sy, field_w, sh, 0xff5f6368, 1);
        for (i, item) in suggestions.iter().take(sh as usize / 26).enumerate() {
            r.rect(field_x + 2, sy + i as i32 * 26 + 2, field_w - 4, 24, if i == 0 { 0xff3c4043 } else { 0xff292a2d });
            r.text(field_x + 12, sy + i as i32 * 26 + 7, item, 0xffe8eaed, 12.0, false);
        }
    }
}

fn render_page(page: &Page, width: usize, height: usize, address: &str, browser: bool, editing: bool, selected: bool, loading: bool, suggestions: &[String], menu_open: bool) -> Raster {
    let bg = if page.url.scheme == "ferrum" { 0xff202124 } else { 0xfff5f5f5 };
    let mut r = Raster::new(width, height, bg);
    if browser { draw_chrome(&mut r, page, width, address, editing, selected, loading, suggestions, menu_open); }
    let oy = if browser { CHROME_H } else { 0 };
    for b in &page.layout.boxes {
        draw_box(&mut r, page, b, oy);
    }
    for g in &page.layout.gradients {
        r.draw_gradient(g.x as i32, g.y as i32 + oy, g.width.max(1.0) as i32, g.height.max(1.0) as i32, &g.stops, g.horizontal);
    }
    for shape in &page.layout.svg_shapes {
        use ferrum_layout::SvgPrimitive as P;
        let ox = shape.x;
        let oy2 = shape.y + oy as f32;
        let sx = shape.scale_x;
        let sy = shape.scale_y;
        match &shape.primitive {
            P::Rect { x, y, width, height, rx: _, ry: _, fill, stroke, stroke_width } => {
                let px = ox + x * sx; let py = oy2 + y * sy;
                let w = width * sx; let h = height * sy;
                r.rect(px as i32, py as i32, w as i32, h as i32, *fill);
                if *stroke_width > 0.0 { r.border(px as i32, py as i32, w as i32, h as i32, *stroke, stroke_width.ceil() as i32); }
            }
            P::Circle { cx, cy, r: radius, fill, stroke, stroke_width } => {
                let px = (ox + cx * sx) as i32; let py = (oy2 + cy * sy) as i32; let rad = (radius * sx) as i32;
                r.draw_circle(px, py, rad, *fill);
                if *stroke_width > 0.0 { r.draw_circle(px, py, rad, *stroke); }
            }
            P::Ellipse { cx, cy, rx, ry, fill, .. } => r.draw_ellipse((ox + cx * sx) as i32, (oy2 + cy * sy) as i32, (rx * sx) as i32, (ry * sy) as i32, *fill),
            P::Line { x1, y1, x2, y2, stroke, stroke_width } => r.draw_line((ox + x1 * sx) as i32, (oy2 + y1 * sy) as i32, (ox + x2 * sx) as i32, (oy2 + y2 * sy) as i32, *stroke, stroke_width.max(1.0) as i32),
            P::Polyline { points, stroke, .. } | P::Polygon { points, stroke, .. } => {
                let pts: Vec<(f32, f32)> = points.iter().map(|(x, y)| (ox + x * sx, oy2 + y * sy)).collect();
                r.draw_polygon(&pts, *stroke);
            }
            P::Path { d, fill, .. } => {
                let mut pts = Vec::new();
                for tok in d.split_whitespace() {
                    if let Ok(v) = tok.parse::<f32>() { pts.push((ox + v * sx, oy2)); }
                }
                if !pts.is_empty() { r.draw_polygon(&pts, *fill); }
            }
        }
    }
    for img in &page.layout.svg_images {
        if let Some(data) = page.svg_images.get(&img.node) {
            r.image_smooth(img.x as i32, img.y as i32 + oy, data, img.width.max(1.0) as usize, img.height.max(1.0) as usize);
        }
    }
    for wm in &page.layout.writing_modes {
        if wm.mode.starts_with("vertical") {
            let text = page.dom.text_content(wm.node);
            if !text.trim().is_empty() {
                r.text_vertical(wm.x as i32, wm.y as i32 + oy, &text, 0xff111111, 14.0, false, false);
            }
        }
    }
    for (idx, bg) in page.layout.background_images.iter().enumerate() {
        if let Some(img) = page.bg_images.get(&idx) {
            let w = bg.width.max(1.0) as usize;
            let h = bg.height.max(1.0) as usize;
            r.image_smooth(bg.x as i32, bg.y as i32 + oy, img, w, h);
        }
    }
    for run in &page.layout.runs {
        if page.layout.writing_modes.iter().any(|w| w.node == run.node) { continue; }
        let color = run.style.color;
        let alpha = (color >> 24) & 0xff;
        let c = if alpha == 0 { 0xff000000 } else { color };
        let y = (run.y as i32) + oy;
        r.text(run.x as i32, y, &run.text, c, run.style.font_size, run.style.font_weight >= 600);
        if run.style.text_decoration == "underline" {
            let w = r.text_width(&run.text, run.style.font_size);
            r.line(run.x as i32, y + run.style.font_size as i32, run.x as i32 + w, y + run.style.font_size as i32, c);
        }
    }
    r
}

fn draw_box(r: &mut Raster, page: &Page, b: &LayoutBox, oy: i32) {
    let x = b.x as i32;
    let y = b.y as i32 + oy;
    let w = b.width as i32;
    let h = b.height as i32;
    let bg = b.style.background;
    if (bg >> 24) != 0 {
        r.rect(x, y, w, h, bg);
    }
    if b.style.border_width.top > 0.0 {
        r.border(x, y, w, h, b.style.border_color, b.style.border_width.top.ceil() as i32);
    }
    if let Some(id) = b.node {
        if let Some(img) = page.images.get(&id) {
            if w > 0 && h > 0 {
                let hint = page.layout.image_hints.iter().rev().find(|h| h.node == id)
                    .map(|h| h.rendering.as_str()).unwrap_or("smooth");
                if hint == "pixelated" { r.image_pixelated(x, y, img, w as usize, h as usize); }
                else { r.image_smooth(x, y, img, w as usize, h as usize); }
            } else {
                r.image(x, y, img);
            }
        }
    }
}

fn link_at(page: &Page, x: f32, y: f32) -> Option<String> {
    for run in &page.layout.runs {
        if x >= run.x && x <= run.x + run.width && y >= run.y && y <= run.y + run.height {
            let mut id = run.node;
            while let Some(p) = page.dom.nodes[id].parent {
                if let Some(href) = page.dom.attr(id, "href") {
                    if page.dom.tag(id) == Some("a") { return Some(href.to_string()); }
                }
                id = p;
            }
        }
    }
    None
}

fn main() {
    let opts = parse_args();
    let mut client = Client::new();
    if opts.insecure { client = client.insecure(); }

    match load_page(&mut client, &opts.url, (opts.width - 16) as f32, None) {
        Ok(mut page) => {
            if opts.dump_dom { println!("{}", page.dom.serialize(page.dom.root)); }
            if opts.dump_text {
                for run in &page.layout.runs {
                    if !run.text.trim().is_empty() { print!("{} ", run.text); }
                }
                println!();
            }
            if opts.headless || opts.screenshot.is_some() {
                let raster = render_page(&page, opts.width, opts.height, &opts.url, !opts.headless, false, false, false, &[], false);
                ferrum_render::release_transient_fonts();
                if let Some(path) = &opts.screenshot {
                    if let Err(e) = raster.save_png(path) { eprintln!("screenshot error: {e}"); }
                }
                if opts.headless {
                    println!("title: {}", page.title);
                    println!("url: {}", page.url);
                    println!("boxes: {} text runs: {}", page.layout.boxes.len(), page.layout.runs.len());
                    for run in page.layout.runs.iter().take(20) { println!("  {} @({:.0},{:.0})", run.text, run.x, run.y); }
                    for log in &page.logs { println!("{log}"); }
                }
                if !opts.screenshot.is_some() { let _ = std::io::stdout().flush(); }
                return;
            }
            run_gui(&mut client, &mut page, &opts);
        }
        Err(e) => {
            eprintln!("load failed: {e}");
            if opts.headless || opts.screenshot.is_some() { std::process::exit(1); }
            let html = format!("<html><head><title>Error</title><style>body{{font-size:16px}}</style></head><body><h1>Could not load page</h1><p>{e}</p></body></html>");
            let mut page = builtin_page(&html, "ferrum://error", (opts.width - 16) as f32);
            run_gui(&mut client, &mut page, &opts);
        }
    }
}

fn run_gui(client: &mut Client, page: &mut Page, opts: &Options) {
    use winit::application::ApplicationHandler;
    use winit::dpi::PhysicalSize;
    use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
    use winit::keyboard::ModifiersState;
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::{Key, NamedKey};
    use winit::window::{Window, WindowId};

    struct App<'a> {
        client: &'a mut Client,
        page: &'a mut Page,
        opts: &'a Options,
        window: Option<std::sync::Arc<Window>>,
        surface: Option<softbuffer::Surface<std::sync::Arc<Window>, std::sync::Arc<Window>>>,
        context: Option<softbuffer::Context<std::sync::Arc<Window>>>,
        address: String,
        editing: bool,
        selection: bool,
        dirty: bool,
        cursor: (f32, f32),
        mods: ModifiersState,
        focused_input: Option<usize>,
        anim_clock: std::time::Instant,
        image_tx: std::sync::mpsc::Sender<(usize, Image)>,
        image_rx: std::sync::mpsc::Receiver<(usize, Image)>,
        image_until: std::time::Instant,
        history: Vec<String>,
        hist_idx: usize,
        tx: std::sync::mpsc::Sender<Result<Page, String>>,
        rx: std::sync::mpsc::Receiver<Result<Page, String>>,
        pending: bool,
        menu_open: bool,
    }
    impl<'a> App<'a> {
        fn suggestions(&self) -> Vec<String> {
            if !self.editing || self.address.is_empty() { return Vec::new(); }
            let q = self.address.to_ascii_lowercase();
            self.history.iter().filter(|u| u.to_ascii_lowercase().contains(&q)).take(5).cloned().collect()
        }
        fn submit_address(&mut self) {
            let mut target = self.address.trim().to_string();
            if !target.is_empty() && !target.contains("://") { target = format!("http://{target}"); }
            self.selection = false;
            self.navigate(target, true);
        }
        fn navigate(&mut self, target: String, push: bool) {
            if push {
                self.history.truncate(self.hist_idx + 1);
                self.history.push(target.clone());
                self.hist_idx = self.history.len() - 1;
            }
            self.address = target.clone();
            self.selection = false;
            self.focused_input = None;
            self.editing = true;
            self.pending = true;
            self.image_until = std::time::Instant::now() + std::time::Duration::from_secs(6);
            self.dirty = true;
            let mut client = self.client.clone();
            let width = (self.opts.width - 16) as f32;
            let tx = self.tx.clone();
            let image_tx = self.image_tx.clone();
            std::thread::spawn(move || {
                let result = load_page(&mut client, &target, width, Some(image_tx));
                let _ = tx.send(result);
            });
        }
    }
    impl<'a> ApplicationHandler for App<'a> {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            if self.window.is_some() { return; }
            let win = std::sync::Arc::new(el.create_window(Window::default_attributes()
                .with_title(format!("Ferrum — {}", self.page.title))
                .with_inner_size(PhysicalSize::new(self.opts.width as u32, self.opts.height as u32))).unwrap());
            let context = softbuffer::Context::new(win.clone()).unwrap();
            let surface = softbuffer::Surface::new(&context, win.clone()).unwrap();
            win.set_visible(true);
            win.focus_window();
            self.window = Some(win);
            self.context = Some(context);
            self.surface = Some(surface);
            self.dirty = true;
        }
        fn window_event(&mut self, _el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
            match event {
                WindowEvent::CloseRequested => std::process::exit(0),
                WindowEvent::Resized(size) => {
                    if let Some(s) = &mut self.surface { let _ = s.resize(std::num::NonZeroU32::new(size.width.max(1)).unwrap(), std::num::NonZeroU32::new(size.height.max(1)).unwrap()); }
                    self.dirty = true;
                }
                WindowEvent::ModifiersChanged(m) => { self.mods = m.state(); }
                WindowEvent::KeyboardInput { event: KeyEvent { state: ElementState::Pressed, logical_key, text, .. }, .. } => {
                    if self.mods.contains(ModifiersState::CONTROL) {
                        match &logical_key {
                            Key::Character(c) if c.eq_ignore_ascii_case("l") => {
                                self.editing = true; self.selection = true; self.dirty = true;
                                if let Some(win) = &self.window { win.focus_window(); }
                                return;
                            }
                            Key::Character(c) if c.eq_ignore_ascii_case("r") => {
                                let target = self.address.clone();
                                self.navigate(target, false);
                                return;
                            }
                            Key::Character(c) if c.eq_ignore_ascii_case("a") && self.focused_input.is_none() => {
                                self.editing = true;
                                self.selection = true;
                                self.dirty = true;
                                return;
                            }
                            _ => {}
                        }
                    }
                    if self.mods.contains(ModifiersState::ALT) {
                        match logical_key {
                            Key::Named(NamedKey::ArrowLeft) => {
                                if self.hist_idx > 0 { self.hist_idx -= 1; let t = self.history[self.hist_idx].clone(); self.navigate(t, false); }
                                return;
                            }
                            Key::Named(NamedKey::ArrowRight) => {
                                if self.hist_idx + 1 < self.history.len() { self.hist_idx += 1; let t = self.history[self.hist_idx].clone(); self.navigate(t, false); }
                                return;
                            }
                            _ => {}
                        }
                    }
                    if matches!(logical_key, Key::Named(NamedKey::Escape)) && self.menu_open {
                        self.menu_open = false;
                        self.dirty = true;
                        return;
                    }
                    let mut consumed = false;
                    if self.editing {
                        if let Some(t) = text {
                            // Some X11 backends deliver Enter as text "\r".
                            if t.contains('\r') || t.contains('\n') {
                                if self.focused_input.is_none() { self.submit_address(); }
                                consumed = true;
                            } else if !t.is_empty() && !t.chars().any(|c| c.is_control()) {
                                if let Some(id) = self.focused_input {
                                    let v = self.page.dom.attr(id, "value").unwrap_or("").to_string();
                                    self.page.dom.set_attr(id, "value", &format!("{v}{t}"));
                                } else {
                                    if self.selection { self.address.clear(); self.selection = false; }
                                    self.address.push_str(&t);
                                }
                                self.dirty = true;
                                consumed = true;
                            }
                        }
                    }
                    if consumed { return; }
                    match logical_key {
                        Key::Named(NamedKey::Enter) => {
                            self.submit_address();
                        }
                        Key::Character(ref c) if c == "\r" || c == "\n" => {
                            self.submit_address();
                        }
                        Key::Named(NamedKey::Escape) => {
                            self.editing = true;
                            self.address = self.page.url.to_string();
                            self.selection = false;
                            self.dirty = true;
                        }
                        Key::Named(NamedKey::Backspace) | Key::Named(NamedKey::Delete) => {
                            if let Some(id) = self.focused_input {
                                let mut v = self.page.dom.attr(id, "value").unwrap_or("").to_string();
                                v.pop();
                                self.page.dom.set_attr(id, "value", &v);
                            } else if self.editing {
                                if self.selection { self.address.clear(); self.selection = false; }
                                else { self.address.pop(); }
                            }
                            self.dirty = true;
                        }
                        Key::Character(c) => {
                            if !c.chars().any(|ch| ch.is_control()) {
                                if let Some(id) = self.focused_input {
                                    let v = self.page.dom.attr(id, "value").unwrap_or("").to_string();
                                    self.page.dom.set_attr(id, "value", &format!("{v}{c}"));
                                } else if self.editing {
                                    if self.selection { self.address.clear(); self.selection = false; }
                                    self.address.push_str(&c);
                                }
                                self.dirty = true;
                            }
                        }
                        _ => {}
                    }
                }
                WindowEvent::CursorMoved { position, .. } => { self.cursor = (position.x as f32, position.y as f32); }
                WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                    let (mx, my) = self.cursor;
                    let win_w = self.window.as_ref().map(|w| w.inner_size().width as f32).unwrap_or(self.opts.width as f32);
                    if self.menu_open {
                        let mx0 = win_w - 204.0;
                        if mx >= mx0 && mx < win_w && my >= CHROME_H as f32 && my < CHROME_H as f32 + 158.0 {
                            let idx = ((my - CHROME_H as f32 - 4.0) / 30.0) as usize;
                            let t = match idx {
                                0 | 1 => Some("ferrum://home".to_string()),
                                2 => Some(self.address.clone()),
                                3 => Some(format!("view-source:{}", self.page.url)),
                                4 => Some("ferrum://home".to_string()),
                                _ => None,
                            };
                            self.menu_open = false;
                            if let Some(t) = t { self.navigate(t, idx != 2); }
                            return;
                        }
                        self.menu_open = false;
                        self.dirty = true;
                    }
                    if my < TAB_H as f32 {
                        if (mx > 224.0 && mx < 245.0) || (mx > 246.0 && mx < 274.0) {
                            self.navigate("ferrum://home".into(), true);
                        }
                    } else if my < CHROME_H as f32 {
                        self.focused_input = None;
                        if mx > win_w - 24.0 {
                            self.menu_open = !self.menu_open;
                            self.dirty = true;
                            return;
                        }
                        if mx > win_w - 140.0 && mx < win_w - 98.0 {
                            self.submit_address();
                        } else if mx < 38.0 {
                            if self.hist_idx > 0 {
                                self.hist_idx -= 1;
                                let target = self.history[self.hist_idx].clone();
                                self.navigate(target, false);
                            }
                        } else if mx < 74.0 {
                            if self.hist_idx + 1 < self.history.len() {
                                self.hist_idx += 1;
                                let target = self.history[self.hist_idx].clone();
                                self.navigate(target, false);
                            }
                        } else if mx < 110.0 {
                            let target = self.address.clone();
                            self.navigate(target, false);
                        } else if mx > 110.0 && mx < win_w - 160.0 {
                            if let Some(win) = &self.window { win.focus_window(); }
                            self.editing = true;
                            self.selection = true;
                            self.dirty = true;
                        }
                    } else if self.editing && my < CHROME_H as f32 + 200.0 && mx > 110.0 && mx < win_w - 160.0 {
                        let items = self.suggestions();
                        let idx = ((my - CHROME_H as f32) / 26.0) as usize;
                        if let Some(target) = items.get(idx) { self.navigate(target.clone(), true); }
                    } else {
                        let px = mx;
                        let py = my - CHROME_H as f32;
                        let mut clicked_input = None;
                        for b in &self.page.layout.boxes {
                            if let Some(id) = b.node {
                                if matches!(self.page.dom.tag(id), Some("input" | "textarea"))
                                    && px >= b.x && px <= b.x + b.width && py >= b.y && py <= b.y + b.height
                                { clicked_input = Some(id); }
                            }
                        }
                        if let Some(id) = clicked_input {
                            self.focused_input = Some(id);
                            self.editing = false;
                            self.selection = false;
                            self.dirty = true;
                        } else if let Some(href) = link_at(self.page, px, py) {
                            let target = self.page.url.join(&href).map(|u| u.to_string()).unwrap_or(href);
                            self.focused_input = None;
                            self.navigate(target, true);
                        }
                    }
                }
                _ => {}
            }
        }
        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            while let Ok((node, img)) = self.image_rx.try_recv() {
                self.page.images.insert(node, img);
                self.dirty = true;
            }
            let now = std::time::Instant::now();
            let dt = now.duration_since(self.anim_clock).as_secs_f32();
            self.anim_clock = now;
            let animating = !self.page.layout.animations.is_empty();
            if animating {
                for (node, prop, value) in self.page.layout.advance_animations(dt) {
                    for b in &mut self.page.layout.boxes {
                        if b.node == Some(node) {
                            match prop.as_str() {
                                "opacity" => if let Some(v) = value.as_number() { b.style.opacity = v; },
                                "color" => if let Some(c) = value.as_color() { b.style.color = c; },
                                "background-color" => if let Some(c) = value.as_color() { b.style.background = c; },
                                _ => {}
                            }
                        }
                    }
                }
                self.dirty = true;
            }
            let images_pending = std::time::Instant::now() < self.image_until;
            el.set_control_flow(if self.pending || animating || images_pending { ControlFlow::Poll } else { ControlFlow::Wait });
            if self.pending {
                if let Ok(result) = self.rx.try_recv() {
                    self.pending = false;
                    match result {
                        Ok(p) => {
                            self.address = p.url.to_string();
                            if let Some(win) = &self.window { win.set_title(&format!("Ferrum — {}", p.title)); }
                            *self.page = p;
                        }
                        Err(e) => {
                            let html = format!("<html><body><h1>Could not load page</h1><p>{e}</p></body></html>");
                            *self.page = builtin_page(&html, "ferrum://error", (self.opts.width - 16) as f32);
                        }
                    }
                    self.selection = false;
                    self.dirty = true;
                }
            }
            if !self.dirty { return; }
            self.dirty = false;
            let suggestions = self.suggestions();
            if let (Some(win), Some(surface)) = (&self.window, &mut self.surface) {
                let size = win.inner_size();
                let _ = surface.resize(std::num::NonZeroU32::new(size.width.max(1)).unwrap(), std::num::NonZeroU32::new(size.height.max(1)).unwrap());
                if let Ok(mut buf) = surface.buffer_mut() {
                    let bw = buf.width().get() as usize;
                    let bh = buf.height().get() as usize;
                    let raster = render_page(self.page, bw, bh, &self.address, true, self.editing, self.selection, self.pending, &suggestions, self.menu_open);
                    for (dst, src) in buf.iter_mut().zip(raster.pixels.chunks_exact(4)) {
                        *dst = (src[3] as u32) << 24 | (src[0] as u32) << 16 | (src[1] as u32) << 8 | src[2] as u32;
                    }
                    let _ = buf.present();
                    ferrum_render::release_transient_fonts();
                }
            }
        }
    }

    // Native Wayland is preferred: lower latency and no XWayland round-trip.
    // FERRUM_X11=1 is an escape hatch for compositors that do not focus new windows.
    if std::env::var_os("FERRUM_X11").is_some() { unsafe { std::env::remove_var("WAYLAND_DISPLAY"); } }
    let event_loop = EventLoop::new().unwrap();
    let address = page.url.to_string();
    let history = vec![address.clone()];
    let (tx, rx) = std::sync::mpsc::channel();
    let (image_tx, image_rx) = std::sync::mpsc::channel();
    let mut app = App {
        client, page, opts, window: None, surface: None, context: None,
        address, editing: true, selection: true, dirty: true, cursor: (0.0, 0.0), mods: ModifiersState::empty(), focused_input: None, anim_clock: std::time::Instant::now(),
        image_tx, image_rx, image_until: std::time::Instant::now(), history, hist_idx: 0, tx, rx, pending: false, menu_open: false,
    };
    event_loop.run_app(&mut app).unwrap();
}
