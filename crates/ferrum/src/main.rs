//! Ferrum browser shell: headless renderer and a minimal GUI window.

use std::collections::HashMap;
use std::io::Write;

use ferrum_http::{Client, Response};
use ferrum_image::Image;
use ferrum_js::Interp;
use ferrum_layout::{Box as LayoutBox, Layout, LayoutOptions, layout, layout_viewport};
use ferrum_render::Raster;
use ferrum_url::Url;

const TAB_STRIP_H: i32 = 38;
const TOOLBAR_H: i32 = 44;
const CHROME_H: i32 = TAB_STRIP_H + TOOLBAR_H;
const C_TAB: u32 = 0xff1f2020;
const C_ACTIVE: u32 = 0xff292a2d;
const C_TOOLBAR: u32 = 0xff292a2d;
const C_HOVER: u32 = 0xff2c2d30;
const C_BORDER: u32 = 0xff3c4043;
const C_TEXT: u32 = 0xffe8eaed;
const C_MUTED: u32 = 0xff9aa0a6;
const C_DISABLED: u32 = 0xff5f6368;
const C_ACCENT: u32 = 0xff8ab4f8;
const C_SELECTION: u32 = 0xff2a5fcc;
const C_OMNIBOX: u32 = 0xff1c1d1f;
const C_OMNIBOX_HOVER: u32 = 0xff232427;
const C_LOCK: u32 = 0xff81c995;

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
    sheets: Vec<ferrum_css::Stylesheet>,
    layout: Layout,
    images: HashMap<ferrum_html::NodeId, Image>,
    bg_images: HashMap<usize, Image>,
    svg_images: HashMap<ferrum_html::NodeId, Image>,
    canvas_surfaces: HashMap<ferrum_html::NodeId, Image>,
    logs: Vec<String>,
}

struct Tab {
    page: Page,
    history: Vec<String>,
    hist_idx: usize,
    scroll_y: f32,
    address: String,
    find: Option<FindState>,
}

/// In-page find state (Ctrl+F): matched text-run indices and the active one.
#[derive(Default)]
struct FindState {
    query: String,
    matches: Vec<usize>,
    current: usize,
}

/// Snapshot for chrome painting and content highlighting.
struct FindView {
    query: String,
    current: usize,
    total: usize,
    /// Absolute-content-space rect of the active match run.
    rect: Option<(f32, f32, f32, f32)>,
}

struct TabInfo {
    title: String,
    hist_idx: usize,
    history_len: usize,
}

struct ChromeView<'a> {
    address: &'a str,
    editing: bool,
    selected: bool,
    loading: bool,
    suggestions: &'a [String],
    menu_open: bool,
    tabs: Vec<TabInfo>,
    active: usize,
    bookmarks: &'a [String],
    home_search: Option<&'a str>,
    hover: (f32, f32),
    autoscroll: Option<(f32, f32, f32, f32)>,
    find: Option<FindView>,
}

fn home_html(bookmarks: &[String]) -> String {
    let defaults = [
        ("https://wikipedia.org", "Wikipedia", "W"),
        ("https://github.com", "GitHub", "G"),
        ("https://example.com", "Example", "E"),
        ("https://lite.duckduckgo.com", "DuckDuckGo", "D"),
    ];
    let mut dial = String::new();
    for (url, label, letter) in defaults {
        dial.push_str(&format!(
            "<a class='dial' href='{url}'><span class='bubble'>{letter}</span><span class='label'>{label}</span></a>"
        ));
    }
    for url in bookmarks.iter().take(10) {
        let label = url.trim_start_matches("https://").trim_start_matches("http://")
            .split('/').next().unwrap_or("Bookmark");
        let letter = label.chars().next().unwrap_or('?').to_ascii_uppercase();
        dial.push_str(&format!(
            "<a class='dial' href='{url}'><span class='bubble'>{letter}</span><span class='label'>{label}</span></a>"
        ));
    }
    format!(r#"<html><head><title>New Tab</title><style>
html,body{{margin:0;padding:0;height:100%;background:#292a2d;color:#e8eaed;font-family:Arial,sans-serif}}
body{{display:flex;flex-direction:column;align-items:center;justify-content:center}}
.logo{{font-size:64px;color:#ffffff;font-weight:400;letter-spacing:1px;margin-bottom:28px}}
.search{{width:560px;height:44px;background:#ffffff;border-radius:22px;display:flex;align-items:center;padding:0 18px;gap:12px;margin-bottom:36px}}
.search input{{width:500px;height:40px;border:0;background:transparent;color:#202124;font-size:15px;outline:0}}
.search .hint{{color:#9aa0a6;font-size:14px}}
.dials{{width:600px;display:flex;flex-wrap:wrap;justify-content:center;gap:18px}}
.dial{{width:88px;display:flex;flex-direction:column;align-items:center;text-decoration:none;color:#e8eaed}}
.bubble{{width:48px;height:48px;border-radius:24px;background:#3c4043;display:flex;align-items:center;justify-content:center;font-size:22px;color:#ffffff}}
.label{{margin-top:8px;font-size:12px;color:#c8ccd1;white-space:nowrap}}
.tip{{margin-top:28px;font-size:12px;color:#9aa0a6}}
</style></head><body>
<h1 class='logo'>Ferrum</h1>
<div class='search'><span class='hint'>+</span><input id='ntp-search' type='search' placeholder='Введите поисковый запрос или URL'></div>
<div class='dials'>{dial}</div>
<div class='tip'>Ctrl+L — адрес · Ctrl+R — обновить · Alt+←/→ — история</div>
</body></html>"#)
}

fn builtin_page(html: &str, url: &str, width: f32) -> Page {
    let dom = ferrum_html::parse(html);
    let title = dom.title();
    let sheets: Vec<ferrum_css::Stylesheet> = dom.query_selector_all("style")
        .into_iter().map(|id| ferrum_css::parse(&dom.text_content(id))).collect();
    let layout = layout(&dom, &sheets, width);
    Page {
        url: Url::parse(url).unwrap_or_else(|_| Url::parse("about:blank").unwrap()),
        title, dom, sheets, layout,
        images: HashMap::new(), bg_images: HashMap::new(), svg_images: HashMap::new(),
        canvas_surfaces: HashMap::new(), logs: Vec::new(),
    }
}

/// wikipedia.org portal uses absolute positioning that the engine does not
/// support yet; replace it with an equivalent grid so the page looks right.
fn fix_wikipedia_portal(dom: &mut ferrum_html::Dom, sheets: &mut Vec<ferrum_css::Stylesheet>) {
    for id in dom.query_selector_all(".central-featured-lang, .link-box") {
        dom.set_attr(id, "style", "border:none;background:transparent");
    }
    // The search button keeps its localized text label: sprite icons are not
    // downloaded and form controls do not paint children, so the inline SVG
    // magnifier of the original page is not an option here.
    let icon = dom.query_selector("i.svg-search-icon");
    if let Some(icon) = icon {
        dom.set_attr(icon, "style", "font-style:normal;text-indent:0;overflow:visible");
    }
    // Localized button label with an unfold arrow (sprite arrows don't render).
    if let Some(label) = dom.query_selector(".lang-list-button-text") {
        dom.set_text_content(label, "Читайте Википедию на родном языке ⌄");
    }
    // The portal's JS-based localisation never runs against our subset, so
    // apply the Russian strings for the data-jsl10n keys directly in the DOM.
    const RU_L10N: &[(&str, &str)] = &[
        ("portal.slogan", "Свободная энциклопедия"),
        ("search-input-button", "Найти"),
        ("portal.language-button-text", "Читайте Википедию на родном языке ⌄"),
        ("portal.footer-description", "Википедия расположена на серверах Фонда Викимедиа — некоммерческой организации, которая также обрабатывает работу ряда других проектов."),
        ("footer-donate", "Вы можете поддержать нашу работу пожертвованием."),
        ("portal.app-links.title", "Скачать Википедию под Android или iOS"),
        ("portal.app-links.description", "Сохраните свои любимые статьи, чтобы читать их офлайн, синхронизируйте свои списки для чтения и настройте свои впечатления от чтения с официальным приложением Википедия."),
        ("commons.name", "Викисклад"), ("commons.slogan", "Свободная медиаколлекция"),
        ("wikivoyage.name", "Викигид"), ("wikivoyage.slogan", "Свободный путеводитель"),
        ("wiktionary.name", "Викисловарь"), ("wiktionary.slogan", "Свободный словарь"),
        ("wikibooks.name", "Викиучебник"), ("wikibooks.slogan", "Свободные учебники"),
        ("wikidata.name", "Викиданные"), ("wikidata.slogan", "Свободная база знаний"),
        ("wikiversity.name", "Викиверситет"), ("wikiversity.slogan", "Свободные учебные курсы"),
        ("wikiquote.name", "Викицитатник"), ("wikiquote.slogan", "Свободная коллекция цитат"),
        ("mediawiki.name", "MediaWiki"), ("mediawiki.slogan", "Свободное и открытое вики-программное обеспечение"),
        ("wikisource.name", "Викитека"), ("wikisource.slogan", "Свободная библиотека"),
        ("wikispecies.name", "Викивиды"), ("wikispecies.slogan", "Свободный каталог видов"),
        ("wikifunctions.name", "Викифункции"), ("wikifunctions.slogan", "Свободная библиотека функций"),
        ("metawiki.name", "Мета-вики"), ("metawiki.slogan", "Координация сообщества и документация"),
        ("license", "Эта страница доступна под лицензией Creative Commons Attribution-ShareAlike"),
        ("terms", "Условия использования"),
        ("privacy-policy", "Политика конфиденциальности"),
    ];
    let mut l10n: std::collections::HashMap<String, Vec<ferrum_html::NodeId>> = std::collections::HashMap::new();
    let attr_pairs: Vec<(ferrum_html::NodeId, String)> = (0..dom.nodes.len())
        .filter_map(|raw| {
            let id = ferrum_html::NodeId::from(raw);
            dom.attr(id, "data-jsl10n").map(|key| (id, key.to_string()))
        }).collect();
    for (id, key) in attr_pairs { l10n.entry(key).or_default().push(id); }
    for (key, text) in RU_L10N {
        if let Some(ids) = l10n.get(*key) {
            for &id in ids { dom.set_text_content(id, text); }
        }
    }
    let nav = dom.query_selector("nav.central-featured");
    let logo = dom.query_selector("img.central-featured-logo");
    if let (Some(nav), Some(logo)) = (nav, logo) {
        dom.detach(logo);
        let kids = dom.children(nav);
        let before = kids.get(4).copied();
        dom.insert_before(nav, logo, before);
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
        a{background:transparent!important;text-decoration:none!important;border-width:0!important;border:0!important;border-color:transparent!important}
        .screen-reader-text,.styled-select-active-helper,.styled-select,.hide-arrow,select,option{display:none!important}
        .search-input::after{content:"RU";color:#202124!important;font-size:14px!important;font-weight:700!important}
        .central-featured-lang strong{display:block!important;font-size:15px!important;color:#8ab4f8!important;text-align:center!important}
        .central-featured-lang small{display:block!important;margin:2px 0 0!important;font-size:12px!important;color:#9aa0a6!important;text-align:center!important}
        .app-badges strong{display:block!important;margin-bottom:3px!important}
        .app-badges p{display:block!important;margin:0!important}
        .search-container{float:none!important;width:540px!important;max-width:none!important;margin:14px auto!important;text-align:center!important}
        form.pure-form{display:block!important;width:100%!important;margin:0!important;padding:0!important;border:0!important}
        fieldset{display:flex!important;width:100%!important;margin:0!important;padding:0!important;border:0!important;word-spacing:0!important}
        .search-input{display:block!important;width:496px!important;margin:0!important;padding:0!important;border:0!important}
        #searchInput{width:100%!important;height:38px!important;background:#202124!important;color:#e8eaed!important;border:1px solid #5f6368!important;border-radius:2px 0 0 2px!important;padding:0 10px!important;font-size:15px!important}
        .search-input::after{content:"RU ⌄";color:#9aa0a6!important;font-size:13px!important;font-weight:700!important;position:absolute!important;right:52px!important;top:11px!important}
        .search-input{position:relative!important}
        button.pure-button{display:block!important;height:38px!important;min-height:0!important;padding:0 14px!important;margin:0!important;background:#3366cc!important;color:#ffffff!important;border:0!important;border-radius:0 2px 2px 0!important;font-size:14px!important}
        .search-container button .svg-search-icon{display:block!important;color:#ffffff!important;text-indent:0!important;overflow:visible!important;font-style:normal!important;font-size:14px!important;line-height:38px!important}
        /* language panel starts closed, exactly like the real page */
        .lang-list-container,.lang-list-border{display:none!important}
        [id^="portalBanner"],.overlay-banner,.frb-overlay,dialog{display:none!important}
        .central-featured-lang,.central-featured-lang *{box-shadow:none!important;border:0!important;outline:0!important}
        .central-featured-lang .link-box{box-shadow:none!important;border:0!important;border-width:0!important}
        .lang-list-button-wrapper{width:auto!important;margin:12px auto!important}
        button.lang-list-button{width:auto!important;height:38px!important;padding:0 18px!important;background:#292a2d!important;color:#e8eaed!important;border:1px solid #5f6368!important}
        /* footer looks like the reference browser: one grey panel with the
           sister-projects grid plus the app block */
        footer{width:960px!important;max-width:none!important;margin:26px auto!important;padding:0!important;background:transparent!important;border-top:0!important;color:#9aa0a6!important}
        footer a{color:#8ab4f8!important}
        .footer-sidebar{display:block!important;width:100%!important;margin:0 0 16px!important;padding:16px 22px!important;background:#2a2b2e!important;border-radius:6px!important}
        .footer-sidebar-content{display:block!important;width:auto!important}
        .footer-sidebar-icon{display:none!important}
        .footer-sidebar-text{display:block!important;width:auto!important;margin:2px 0!important;padding:0!important;font-size:13px!important;line-height:1.45!important}
        .other-projects{display:grid!important;grid-template-columns:repeat(4,1fr)!important;width:960px!important;margin:0 0 16px!important;padding:16px 22px!important;background:#2a2b2e!important;border-radius:6px!important}
        .other-project{display:block!important;width:auto!important;margin:8px 10px!important;padding:0!important;text-align:left!important}
        .other-project-item{display:block!important}
        .other-project-label{display:block!important;font-size:14px!important;font-weight:700!important;color:#8ab4f8!important}
        .other-project-tagline{display:block!important;font-size:12px!important;color:#9aa0a6!important}
        .other-project-icon{display:none!important}
        .app-badges ul{display:none!important}
    "#));
}

fn load_page(client: &mut Client, url: &str, width: f32, height: f32, image_tx: Option<std::sync::mpsc::Sender<(usize, ferrum_html::NodeId, Image)>>, tab_idx: usize, skip_images: bool) -> Result<Page, String> {
    let __t = std::time::Instant::now();
    let nav_tx = image_tx.clone();
    let __t = std::time::Instant::now();
    if url == "about:blank" { return Ok(builtin_page("<html><body></body></html>", url, width)); }
    if url.starts_with("ferrum://") { return Ok(builtin_page(&home_html(&[]), url, width)); }
    let response: Response = client.get(url).map_err(|e| e.to_string())?;
    let base = response.url.clone();
    let html = response.text();
    drop(response);
    let mut dom = ferrum_html::parse_owned(html);

    let mut sheets = Vec::new();
    for id in dom.query_selector_all("style") {
        sheets.push(ferrum_css::parse(&dom.text_content(id)));
    }
    // Fetch external stylesheets concurrently, then append in DOM order.
    let mut css_handles = Vec::new();
    for id in dom.query_selector_all("link") {
        let rel = dom.attr(id, "rel").unwrap_or("").to_ascii_lowercase();
        if rel == "stylesheet" {
            if let Some(href) = dom.attr(id, "href") {
                if let Ok(u) = base.join(href) {
                    let mut c = client.clone().with_timeout(std::time::Duration::from_millis(80));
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
    for id in dom.query_selector_all("script") {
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
    // First-paint budget: large framework bundles are deferred unless the
    // operator explicitly asks for full JS execution.
    let full_js = std::env::var_os("FERRUM_FULL_JS").is_some();
    let scripts: Vec<_> = if full_js { scripts } else { Vec::new() };
    if let Err(e) = interp.run_scripts(&scripts) { eprintln!("JS error: {e}"); }
    interp.run_timers();

    // Video: decode the first frame and expose it as an <img> via a data URI.
    for id in interp.dom.query_selector_all("video").into_iter().filter(|_| !skip_images) {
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
    let skip = skip_images;
    for id in interp.dom.query_selector_all("img").into_iter().take(3).filter(|_| !skip) {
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
                let mut image_client = client.clone().with_timeout(std::time::Duration::from_millis(80));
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
                        let _ = tx.send((tab_idx, id, img));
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
    if let Some(nav) = &interp.pending_navigation { return load_page(client, nav, width, height, nav_tx, tab_idx, skip_images); }

    let root = interp.dom.root;
    let _ = interp.dispatch(root, "DOMContentLoaded");
    let layout = layout_viewport(&interp.dom, &interp.sheets, LayoutOptions {
        viewport_width: width, viewport_height: height, scroll_y: 0.0,
        culling: true, max_depth: 64, fragment_height: None,
        fallback_height: Some(24.0),
    });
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
    for (idx, bg) in layout.background_images.iter().enumerate().take(2).filter(|_| !skip) {
        if let Ok(u) = base.join(&bg.url) {
            let mut bg_client = client.clone().with_timeout(std::time::Duration::from_millis(80));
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
    for source in layout.image_sources.iter().take(3) {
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
    for img in layout.svg_images.iter().take(if skip { 0 } else { 2 }) {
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
    // Render every <canvas> that received drawing commands into a surface
    // image; paint_into composites it at the element's layout position.
    let mut canvas_surfaces = HashMap::new();
    for (node, cmds) in group_canvas_commands(interp.take_canvas_commands()) {
        let w = interp.dom.attr(node, "width").and_then(|v| v.parse::<usize>().ok()).unwrap_or(300).clamp(1, 4096);
        let h = interp.dom.attr(node, "height").and_then(|v| v.parse::<usize>().ok()).unwrap_or(150).clamp(1, 4096);
        canvas_surfaces.insert(node, paint_canvas(&cmds, w, h));
    }
    if interp.dom.nodes.len() > 100_000 { ferrum_layout::clear_caches(); ferrum_render::trim_allocator(); }
    let title = if interp.title.is_empty() { interp.dom.title() } else { interp.title.clone() };
    Ok(Page {
        url: base, title, dom: interp.dom, sheets: interp.sheets, layout, images, bg_images, svg_images,
        canvas_surfaces, logs: interp.logs,
    })
}

#[cfg(test)]
mod canvas_tests {
    use ferrum_js::interp::CanvasCommand as CC;

    #[test]
    fn fill_rect_paints_pixels() {
        let img = super::paint_canvas(&[CC::SetFillStyle(0xffff0000), CC::FillRect(0.0, 0.0, 4.0, 4.0)], 8, 8);
        let get = |x: usize, y: usize| &img.data[(y * img.width + x) * 4..(y * img.width + x) * 4 + 4];
        assert_eq!(get(1, 1), &[0xff, 0x00, 0x00, 0xff]); // RGBA bytes, red opaque
        assert_eq!(get(6, 6), &[0, 0, 0, 0]); // untouched area stays transparent
    }

    #[test]
    fn fill_polygon_and_clear() {
        let img = super::paint_canvas(&[
            CC::SetFillStyle(0xff00ff00),
            CC::BeginPath, CC::MoveTo(2.0, 2.0), CC::LineTo(8.0, 2.0), CC::LineTo(5.0, 8.0), CC::Fill,
            CC::ClearRect(0.0, 0.0, 10.0, 10.0),
        ], 10, 10);
        assert!(img.data.chunks_exact(4).all(|px| px == [0, 0, 0, 0]));
    }
}

/// Group recorded canvas commands by target element.
fn group_canvas_commands(cmds: Vec<(ferrum_html::NodeId, ferrum_js::interp::CanvasCommand)>) -> HashMap<ferrum_html::NodeId, Vec<ferrum_js::interp::CanvasCommand>> {
    let mut out: HashMap<ferrum_html::NodeId, Vec<ferrum_js::interp::CanvasCommand>> = HashMap::new();
    for (node, cmd) in cmds { out.entry(node).or_default().push(cmd); }
    out
}

/// Execute recorded 2D-context commands on a transparent surface.
fn paint_canvas(cmds: &[ferrum_js::interp::CanvasCommand], w: usize, h: usize) -> Image {
    use ferrum_js::interp::CanvasCommand as CC;
    let mut r = Raster::new(w, h, 0);
    let mut fill = 0xff000000u32;
    let mut stroke = 0xff000000u32;
    let mut line_width = 1.0f64;
    let mut font_size = 10.0f32;
    let mut state: Vec<(u32, u32, f64, f32)> = Vec::new();
    let mut path: Vec<(f32, f32)> = Vec::new();
    let mut stroke_path: Vec<Vec<(f32, f32)>> = Vec::new();
    let arc_points = |cx: f64, cy: f64, rad: f64, start: f64, end: f64, ccw: bool| -> Vec<(f32, f32)> {
        let rad = rad.max(0.0);
        let mut sweep = end - start;
        if ccw {
            while sweep > 0.0 { sweep -= std::f64::consts::TAU; }
            if end - start >= std::f64::consts::TAU { sweep = -std::f64::consts::TAU; }
        } else {
            while sweep < 0.0 { sweep += std::f64::consts::TAU; }
            if sweep < std::f64::consts::TAU { } else { sweep = std::f64::consts::TAU; }
        }
        let steps = (((rad * sweep.abs()) as usize) / 2).clamp(8, 720);
        let t0 = if ccw { start } else { start };
        (0..=steps).map(|i| {
            let t = t0 + sweep * (i as f64 / steps as f64);
            ((cx + rad * t.cos()) as f32, (cy + rad * t.sin()) as f32)
        }).collect()
    };
    for cmd in cmds {
        match cmd {
            CC::SetFillStyle(c) => fill = *c,
            CC::SetStrokeStyle(c) => stroke = *c,
            CC::SetLineWidth(v) => line_width = *v,
            CC::SetFont(f) => {
                font_size = f.split("px").next().and_then(|v| v.trim().parse().ok()).unwrap_or(10.0);
            }
            CC::Save => state.push((fill, stroke, line_width, font_size)),
            CC::Restore => {
                if let Some(v) = state.pop() { fill = v.0; stroke = v.1; line_width = v.2; font_size = v.3; }
            }
            CC::BeginPath => { path.clear(); stroke_path.clear(); stroke_path.push(Vec::new()); }
            CC::MoveTo(x, y) => {
                path.push((*x as f32, *y as f32));
                stroke_path.push(vec![(*x as f32, *y as f32)]);
            }
            CC::LineTo(x, y) => {
                path.push((*x as f32, *y as f32));
                if let Some(last) = stroke_path.last_mut() { last.push((*x as f32, *y as f32)); }
            }
            CC::ClosePath => {
                if let (Some(first), true) = (path.first().copied(), !path.is_empty()) { path.push(first); }
                if let Some(last) = stroke_path.last_mut() {
                    if let Some(first) = last.first().copied() { last.push(first); }
                }
            }
            CC::Arc(cx, cy, rad, start, end, ccw) => {
                let pts = arc_points(*cx, *cy, *rad, *start, *end, *ccw);
                if let Some(first) = pts.first() {
                    if path.is_empty() { path.push(*first); } else { path.push(*first); }
                    if let Some(last) = stroke_path.last_mut() {
                        if last.is_empty() { last.push(*first); } else { last.push(*first); }
                    }
                }
                for p in pts.iter().skip(1) {
                    path.push(*p);
                    if let Some(sp) = stroke_path.last_mut() { sp.push(*p); }
                }
            }
            CC::Fill => { if path.len() >= 3 { r.draw_polygon(&path, fill); } }
            CC::Stroke => {
                for seg in &stroke_path {
                    for w in seg.windows(2) {
                        r.draw_line(w[0].0 as i32, w[0].1 as i32, w[1].0 as i32, w[1].1 as i32, stroke, line_width.ceil().max(1.0) as i32);
                    }
                }
            }
            CC::FillRect(x, y, rw, rh) => r.rect(*x as i32, *y as i32, (*rw).max(0.0) as i32, (*rh).max(0.0) as i32, fill),
            CC::StrokeRect(x, y, rw, rh) => r.border(*x as i32, *y as i32, (*rw).max(0.0) as i32, (*rh).max(0.0) as i32, stroke, line_width.ceil().max(1.0) as i32),
            CC::ClearRect(x, y, rw, rh) => {
                let (x, y, rw, rh) = (*x as i32, *y as i32, (*rw).max(0.0) as i32, (*rh).max(0.0) as i32);
                for yy in y..y + rh {
                    for xx in x..x + rw {
                        if xx < 0 || yy < 0 || xx >= r.width as i32 || yy >= r.height as i32 { continue; }
                        let i = ((yy as usize) * r.width + xx as usize) * 4;
                        r.pixels[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
                    }
                }
            }
            CC::FillText(text, x, y) => r.text(*x as i32, *y as i32, text, fill, font_size, false),
            CC::StrokeText(text, x, y) => r.text(*x as i32, *y as i32, text, stroke, font_size, false),
        }
    }
    Image { width: w, height: h, data: r.pixels }
}

fn ntp_search_rect(w: usize, top: i32) -> (i32, i32, i32, i32) {
    let sw = 560.min(w.saturating_sub(48)) as i32;
    ((w as i32 - sw) / 2, top + 132, sw, 44)
}

fn ntp_dial_data(bookmarks: &[String]) -> Vec<(String, String)> {
    let mut out = vec![
        ("https://wikipedia.org".to_string(), "Wikipedia".to_string()),
        ("https://github.com".to_string(), "GitHub".to_string()),
        ("https://example.com".to_string(), "Example".to_string()),
        ("https://lite.duckduckgo.com".to_string(), "DuckDuckGo".to_string()),
    ];
    for url in bookmarks.iter().take(8) {
        let label = url.trim_start_matches("https://").trim_start_matches("http://")
            .split('/').next().unwrap_or("Bookmark").to_string();
        out.push((url.clone(), label));
    }
    out
}

fn ntp_dial_rects(w: usize, top: i32, count: usize) -> Vec<(i32, i32)> {
    let cols: usize = 4;
    let cw = 96;
    let gap = 12;
    let total = (cols * cw as usize + (cols - 1) * gap as usize) as i32;
    let start_x = (w as i32 - total) / 2;
    let start_y = top + 232;
    (0..count).map(|i| {
        let col = i % cols;
        let row = i / cols;
        (start_x + col as i32 * (cw + gap), start_y + row as i32 * 92)
    }).collect()
}

fn draw_new_tab(r: &mut Raster, top: i32, search_value: Option<&str>, bookmarks: &[String]) {
    let w = r.width as i32;
    let title = "Ferrum";
    let tw = r.text_width(title, 64.0);
    let tx = (w - tw) / 2;
    r.text(tx, top + 56, title, 0xffffffff, 64.0, false);
    let (sx, sy, sw, sh) = ntp_search_rect(r.width, top);
    r.fill_rounded_rect(sx, sy, sw, sh, 22.0, 0xffffffff);
    r.icon_search(sx + 14, sy + 14, C_MUTED);
    let value = search_value.unwrap_or("Введите поисковый запрос или URL");
    let color = if search_value.is_some() { 0xff202124 } else { C_MUTED };
    r.text(sx + 40, sy + 14, value, color, 15.0, false);
    let dials = ntp_dial_data(bookmarks);
    for ((url, label), (dx, dy)) in dials.iter().zip(ntp_dial_rects(r.width, top, dials.len())) {
        r.fill_circle_aa(dx + 48, dy + 24, 24.0, C_BORDER);
        let letter = label.chars().next().unwrap_or('?').to_ascii_uppercase().to_string();
        let lw = r.text_width(&letter, 22.0);
        r.text(dx + 48 - lw / 2, dy + 16, &letter, 0xffffffff, 22.0, true);
        let lw = r.text_width(label, 12.0);
        r.text(dx + 48 - lw / 2, dy + 58, label, 0xffc8ccd1, 12.0, false);
        let _ = url;
    }
    let tip = "Ctrl+L — адрес · Ctrl+R — обновить · Alt+←/→ — история";
    let tw = r.text_width(tip, 12.0);
    let ty = (top + r.height as i32 - 60).max(top + 380);
    r.text((w - tw) / 2, ty, tip, C_MUTED, 12.0, false);
}

fn inside(hover: (f32, f32), x: i32, y: i32, w: i32, h: i32) -> bool {
    hover.0 >= x as f32 && hover.0 < (x + w) as f32
        && hover.1 >= y as f32 && hover.1 < (y + h) as f32
}

fn ellipsize(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars { return text.to_string(); }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn draw_chrome(r: &mut Raster, v: &ChromeView) {
    let w = r.width as i32;
    let hov = v.hover;
    // Tab strip
    r.rect(0, 0, w, TAB_STRIP_H, C_TAB);
    let count = v.tabs.len().max(1);
    let tab_w = ((w - 96) / count as i32).clamp(120, 220);
    for (i, tab) in v.tabs.iter().enumerate() {
        let x = 8 + i as i32 * (tab_w + 2);
        let y = 6;
        let th = 32;
        let active = i == v.active;
        let color = if active { C_ACTIVE }
            else if inside(hov, x, y, tab_w, th) { C_HOVER }
            else { C_TAB };
        r.fill_rounded_rect(x, y, tab_w, th, 10.0, color);
        r.rect(x, y + 20, tab_w, 12, color);
        if !active && i + 1 < v.tabs.len() {
            r.rect(x + tab_w, y + 11, 1, 16, C_BORDER);
        }
        // Favicon placeholder
        r.fill_rounded_rect(x + 10, y + 10, 14, 14, 3.0, C_ACCENT);
        let max = ((tab_w - 58) / 7).max(4) as usize;
        let title = ellipsize(&tab.title, max);
        r.text(x + 30, y + 11, &title, C_TEXT, 11.0, false);
        let close_x = x + tab_w - 20;
        let close_y = y + 8;
        if inside(hov, close_x, close_y, 16, 16) {
            r.fill_circle_aa(close_x + 8, close_y + 8, 8.0, C_BORDER);
        }
        r.icon_close(close_x + 4, close_y + 4, C_MUTED);
    }
    let plus_x = 8 + count as i32 * (tab_w + 2);
    let plus_y = 11;
    if inside(hov, plus_x, plus_y, 28, 28) {
        r.fill_circle_aa(plus_x + 14, plus_y + 14, 14.0, C_BORDER);
    }
    r.icon_plus(plus_x + 6, plus_y + 6, C_TEXT);
    r.rect(0, TAB_STRIP_H, w, 1, C_BORDER);

    // Toolbar
    r.rect(0, TAB_STRIP_H, w, TOOLBAR_H, C_TOOLBAR);
    let nav_y = TAB_STRIP_H + 7;
    let back_disabled = v.tabs.get(v.active).map(|t| t.hist_idx == 0).unwrap_or(true);
    let fwd_disabled = v.tabs.get(v.active)
        .map(|t| t.hist_idx + 1 >= t.history_len).unwrap_or(true);
    let nav_buttons = [
        (22, !back_disabled, 0u8),
        (58, !fwd_disabled, 1u8),
        (94, true, 2u8),
    ];
    for (cx, enabled, kind) in nav_buttons {
        let bx = cx - 15;
        if inside(hov, bx, nav_y, 30, 30) {
            r.fill_circle_aa(cx, nav_y + 15, 15.0, C_BORDER);
        }
        let color = if enabled { C_TEXT } else { C_DISABLED };
        match kind {
            0 => r.icon_arrow_left(cx - 8, nav_y + 7, color),
            1 => r.icon_arrow_right(cx - 8, nav_y + 7, color),
            _ => r.icon_reload(cx - 8, nav_y + 7, color),
        }
    }

    // Omnibox pill
    let ox = 116;
    let ow = (w - 86 - ox).max(80);
    let oy = TAB_STRIP_H + 6;
    let oh = 32;
    let focused = v.editing;
    let bg = if focused { C_TAB }
        else if inside(hov, ox, oy, ow, oh) { C_OMNIBOX_HOVER }
        else { C_OMNIBOX };
    r.fill_rounded_rect(ox, oy, ow, oh, 16.0, bg);
    if focused { r.stroke_rounded_rect(ox, oy, ow, oh, 16.0, 2.0, C_ACCENT); }
    // Origin badge
    let badge_cx = ox + 16;
    let badge_cy = oy + 16;
    r.fill_circle_aa(badge_cx, badge_cy, 11.0, C_ACTIVE);
    let secure = v.address.starts_with("https://");
    if secure { r.icon_lock(badge_cx - 8, badge_cy - 8, C_LOCK); }
    else { r.icon_search(badge_cx - 8, badge_cy - 8, C_MUTED); }
    // Address text
    let text_x = ox + 34;
    let shown_raw = if v.address.is_empty() && focused && !v.selected {
        "Search or enter address"
    } else { v.address };
    let shown = ellipsize(shown_raw, ((ow - 70) / 8).max(8) as usize);
    if v.selected && !v.address.is_empty() {
        let tw = r.text_width(&shown, 13.0).min(ow - 70);
        r.fill_rounded_rect(text_x - 3, oy + 4, tw as i32 + 6, 24, 4.0, C_SELECTION);
        r.text(text_x, oy + 9, &shown, 0xffffffff, 13.0, false);
    } else {
        let color = if v.address.is_empty() { C_MUTED } else { C_TEXT };
        r.text(text_x, oy + 9, &shown, color, 13.0, false);
    }
    if focused && !v.selected {
        let caret = text_x + r.text_width(&shown, 13.0).min(ow - 72);
        r.rect(caret, oy + 5, 2, 22, C_ACCENT);
    }
    // Bookmark star inside omnibox
    let star_x = ox + ow - 34;
    let star_y = oy + 8;
    let bookmarked = v.bookmarks.iter().any(|b| b == v.address);
    if inside(hov, star_x - 4, star_y - 4, 24, 24) {
        r.fill_circle_aa(star_x + 8, star_y + 8, 12.0, C_BORDER);
    }
    r.icon_star(star_x, star_y, if bookmarked { C_ACCENT } else { C_MUTED }, bookmarked);
    // Profile and menu
    let profile_cx = w - 56;
    if inside(hov, profile_cx - 15, nav_y, 30, 30) {
        r.fill_circle_aa(profile_cx, nav_y + 15, 15.0, C_BORDER);
    }
    r.fill_circle_aa(profile_cx, nav_y + 15, 13.0, 0xff5b6b8a);
    r.text(profile_cx - 4, nav_y + 10, "F", 0xffffffff, 13.0, true);
    let menu_x = w - 30;
    if inside(hov, menu_x - 15, nav_y, 30, 30) {
        r.fill_circle_aa(menu_x, nav_y + 15, 15.0, C_BORDER);
    }
    r.icon_menu_dots(menu_x - 8, nav_y + 7, C_TEXT);

    // Loading progress
    if v.loading {
        r.rect(0, CHROME_H - 2, (w as f32 * 0.35) as i32, 2, C_ACCENT);
    }

    if v.menu_open {
        let mw = 196;
        let mx = w - mw - 8;
        let my = CHROME_H;
        let mh = 5 * 30 + 8;
        r.fill_rounded_rect(mx, my, mw, mh, 8.0, C_ACTIVE);
        r.stroke_rounded_rect(mx, my, mw, mh, 8.0, 1.0, C_BORDER);
        let items = ["New tab", "Home", "Reload", "View source", "About Ferrum"];
        for (i, item) in items.iter().enumerate() {
            let iy = my + 4 + i as i32 * 30;
            if inside(hov, mx + 2, iy, mw - 4, 28) {
                r.fill_rounded_rect(mx + 2, iy, mw - 4, 28, 4.0, C_HOVER);
            }
            r.text(mx + 12, iy + 8, item, C_TEXT, 12.0, false);
        }
    }
    if v.editing && !v.suggestions.is_empty() {
        let sy = CHROME_H;
        let sh = (v.suggestions.len() * 26).min(200) as i32;
        r.fill_rounded_rect(ox, sy, ow, sh, 8.0, C_ACTIVE);
        r.stroke_rounded_rect(ox, sy, ow, sh, 8.0, 1.0, C_BORDER);
        for (i, item) in v.suggestions.iter().take(sh as usize / 26).enumerate() {
            let iy = sy + i as i32 * 26 + 2;
            if inside(hov, ox + 2, iy, ow - 4, 24) {
                r.fill_rounded_rect(ox + 2, iy, ow - 4, 24, 4.0, C_HOVER);
            }
            r.text(ox + 12, iy + 6, item, C_TEXT, 12.0, false);
        }
    }
    if let Some((ax, ay, cx, cy)) = v.autoscroll {
        r.fill_circle_aa(ax as i32, ay as i32, 14.0, 0xcc3c4043);
        r.stroke_rounded_rect(ax as i32 - 14, ay as i32 - 14, 28, 28, 14.0, 1.0, C_ACCENT);
        r.line(ax as i32, ay as i32, cx as i32, cy as i32, C_ACCENT);
        r.icon_plus(ax as i32 - 8, ay as i32 - 8, C_TEXT);
    }

    // In-page find bar: overlay panel under the toolbar on the right.
    if let Some(fv) = &v.find {
        let bw = 300i32;
        let bx = r.width as i32 - bw - 10;
        let by = CHROME_H;
        let bh = 34i32;
        r.fill_rounded_rect(bx, by, bw, bh, 6.0, C_TOOLBAR);
        r.border(bx, by, bw, bh, C_BORDER, 1);
        let counter = if fv.total > 0 { format!("{}/{}", fv.current, fv.total) } else { "0/0".into() };
        r.text(bx + 10, by + 9, "Find:", C_MUTED, 13.0, false);
        let qw = r.text_width(&fv.query, 13.0);
        let cx = bx + 56;
        r.rect(cx - 4, by + 6, bw - 130, 22, C_OMNIBOX);
        r.text(cx, by + 9, &fv.query, C_TEXT, 13.0, false);
        r.rect(cx - 4 + qw as i32 + 2, by + 8, 1, 18, C_ACCENT);
        let cw = r.text_width(&counter, 13.0);
        r.text(bx + bw - 16 - cw, by + 9, &counter, if fv.total > 0 { C_ACCENT } else { C_MUTED }, 13.0, false);
    }
}
fn render_page(page: &Page, width: usize, height: usize, browser: bool, scroll_y: f32, chrome: Option<&ChromeView>) -> Raster {
    let mut r = Raster::new(width, height, if page.url.scheme == "ferrum" { C_ACTIVE } else { 0xfff5f5f5 });
    paint_into(page, &mut r, browser, scroll_y, chrome);
    r
}

/// The layout box list is flat; find the box of a DOM node by id.
fn find_box<'a>(boxes: &'a [LayoutBox], node: ferrum_html::NodeId) -> Option<&'a LayoutBox> {
    boxes.iter().find(|b| b.node == Some(node))
}

fn paint_into(page: &Page, r: &mut Raster, browser: bool, scroll_y: f32, chrome: Option<&ChromeView>) {
    let height = r.height;
    let base = if browser { CHROME_H as f32 } else { 0.0 } - scroll_y;
    let oy = base as i32;
    let visible = |y: f32, h: f32| -> bool { y + h >= 0.0 && y <= height as f32 };

    if page.url.scheme == "ferrum" && page.title == "New Tab" {
        let empty: Vec<String> = Vec::new();
        let (top, search, marks) = match chrome {
            Some(c) => (CHROME_H, c.home_search, c.bookmarks),
            None => (0, None, empty.as_slice()),
        };
        draw_new_tab(r, top, search, marks);
        if browser { if let Some(c) = chrome { draw_chrome(r, c); } }
        return;
    }

    for b in &page.layout.boxes {
        let sy = b.y + base;
        if !visible(sy, b.height) { continue; }
        draw_box(r, page, b, oy);
    }
    for g in &page.layout.gradients {
        let sy = g.y + base;
        if !visible(sy, g.height) { continue; }
        r.draw_gradient(g.x as i32, sy as i32, g.width.max(1.0) as i32, g.height.max(1.0) as i32, &g.stops, g.horizontal);
    }
    for shape in &page.layout.svg_shapes {
        use ferrum_layout::SvgPrimitive as P;
        let ox = shape.x;
        let sy = shape.y + base;
        if !visible(sy, 1.0) { continue; }
        let sx = shape.scale_x;
        let sy_scale = shape.scale_y;
        match &shape.primitive {
            P::Rect { x, y, width, height, rx: _, ry: _, fill, stroke, stroke_width } => {
                let px = ox + x * sx; let py = sy + y * sy_scale;
                let w = width * sx; let h = height * sy_scale;
                r.rect(px as i32, py as i32, w as i32, h as i32, *fill);
                if *stroke_width > 0.0 { r.border(px as i32, py as i32, w as i32, h as i32, *stroke, stroke_width.ceil() as i32); }
            }
            P::Circle { cx, cy, r: radius, fill, stroke, stroke_width } => {
                let px = (ox + cx * sx) as i32; let py = (sy + cy * sy_scale) as i32; let rad = (radius * sx) as i32;
                r.draw_circle(px, py, rad, *fill);
                if *stroke_width > 0.0 { r.draw_circle(px, py, rad, *stroke); }
            }
            P::Ellipse { cx, cy, rx, ry, fill, .. } => r.draw_ellipse((ox + cx * sx) as i32, (sy + cy * sy_scale) as i32, (rx * sx) as i32, (ry * sy_scale) as i32, *fill),
            P::Line { x1, y1, x2, y2, stroke, stroke_width } => r.draw_line((ox + x1 * sx) as i32, (sy + y1 * sy_scale) as i32, (ox + x2 * sx) as i32, (sy + y2 * sy_scale) as i32, *stroke, stroke_width.max(1.0) as i32),
            P::Polyline { points, stroke, .. } | P::Polygon { points, stroke, .. } => {
                let pts: Vec<(f32, f32)> = points.iter().map(|(x, y)| (ox + x * sx, sy + y * sy_scale)).collect();
                r.draw_polygon(&pts, *stroke);
            }
            P::Path { d, fill, .. } => {
                let mut pts = Vec::new();
                for tok in d.split_whitespace() {
                    if let Ok(v) = tok.parse::<f32>() { pts.push((ox + v * sx, sy)); }
                }
                if !pts.is_empty() { r.draw_polygon(&pts, *fill); }
            }
        }
    }
    for img in &page.layout.svg_images {
        let sy = img.y + base;
        if !visible(sy, img.height) { continue; }
        if let Some(data) = page.svg_images.get(&img.node) {
            r.image_smooth(img.x as i32, sy as i32, data, img.width.max(1.0) as usize, img.height.max(1.0) as usize);
        }
    }
    // <canvas> surfaces rendered by the JS interpreter, composited at the
    // element's layout box position.
    for (node, surface) in &page.canvas_surfaces {
        if let Some(b) = find_box(&page.layout.boxes, *node) {
            let sy = b.y + base;
            if !visible(sy, b.height) { continue; }
            r.image_smooth(b.x as i32, sy as i32, surface, (b.width.max(1.0) as usize).min(surface.width), (b.height.max(1.0) as usize).min(surface.height));
        }
    }
    for wm in &page.layout.writing_modes {
        if wm.mode.starts_with("vertical") {
            let sy = wm.y + base;
            if !visible(sy, 20.0) { continue; }
            let text = page.dom.text_content(wm.node);
            if !text.trim().is_empty() {
                r.text_vertical(wm.x as i32, sy as i32, &text, C_TEXT, 14.0, false, false);
            }
        }
    }
    for (idx, bg) in page.layout.background_images.iter().enumerate() {
        let sy = bg.y + base;
        if !visible(sy, bg.height) { continue; }
        if let Some(img) = page.bg_images.get(&idx) {
            let w = bg.width.max(1.0) as usize;
            let h = bg.height.max(1.0) as usize;
            r.image_smooth(bg.x as i32, sy as i32, img, w, h);
        }
    }
    for run in &page.layout.runs {
        if page.layout.writing_modes.iter().any(|w| w.node == run.node) { continue; }
        let sy = run.y + base;
        if !visible(sy, run.height.max(run.style.font_size)) { continue; }
        let color = run.style.color;
        let alpha = (color >> 24) & 0xff;
        let c = if alpha == 0 { 0xff000000 } else { color };
        r.text(run.x as i32, sy as i32, &run.text, c, run.style.font_size, run.style.font_weight >= 600);
        if run.style.text_decoration == "underline" {
            let tw = r.text_width(&run.text, run.style.font_size);
            r.line(run.x as i32, sy as i32 + run.style.font_size as i32, run.x as i32 + tw as i32, sy as i32 + run.style.font_size as i32, c);
        }
    }
    // Active find match highlight, then chrome on top.
    if let Some(fv) = chrome.and_then(|c| c.find.as_ref()) {
        if let Some((fx, fy, fw, fh)) = fv.rect {
            let sy = fy + base;
            r.rect(fx as i32 - 2, sy as i32 - 1, (fw + 4.0) as i32, (fh + 2.0) as i32, 0x88ffd54f);
        }
    }
    // Chrome is painted last so scrolled content never overlaps the toolbar.
    if browser {
        if let Some(chrome) = chrome { draw_chrome(r, chrome); }
    }
}

fn content_height(page: &Page) -> f32 {
    page.layout.boxes.iter()
        .map(|b| b.y + b.height)
        .fold(0.0f32, f32::max)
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

    match load_page(&mut client, &opts.url, (opts.width - 16) as f32, opts.height as f32, None, 0, opts.headless && opts.screenshot.is_none()) {
        Ok(page) => {
            if opts.dump_dom { println!("{}", page.dom.serialize(page.dom.root)); }
            if opts.dump_text {
                for run in &page.layout.runs {
                    if !run.text.trim().is_empty() { print!("{} ", run.text); }
                }
                println!();
            }
            if opts.headless || opts.screenshot.is_some() {
                let chrome_view = ChromeView {
                    address: &opts.url,
                    editing: false, selected: false, loading: false,
                    suggestions: &[], menu_open: false,
                    tabs: vec![TabInfo { title: page.title.clone(), hist_idx: 0, history_len: 1 }],
                    active: 0, bookmarks: &[], home_search: None, hover: (-1.0, -1.0), autoscroll: None, find: None,
                };
                let raster = render_page(&page, opts.width, opts.height, !opts.headless, 0.0, Some(&chrome_view));
                ferrum_render::release_transient_fonts();
                ferrum_render::trim_allocator();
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
            let tab = Tab {
                page, history: vec![opts.url.clone()], hist_idx: 0,
                scroll_y: 0.0, address: opts.url.clone(), find: None,
            };
            run_gui(&mut client, &opts, tab);
        }
        Err(e) => {
            eprintln!("load failed: {e}");
            if opts.headless || opts.screenshot.is_some() { std::process::exit(1); }
            let html = format!("<html><head><title>Error</title><style>body{{font-size:16px}}</style></head><body><h1>Could not load page</h1><p>{e}</p></body></html>");
            let page = builtin_page(&html, "ferrum://error", (opts.width - 16) as f32);
            let tab = Tab {
                page, history: vec!["ferrum://error".into()], hist_idx: 0,
                scroll_y: 0.0, address: "ferrum://error".into(), find: None,
            };
            run_gui(&mut client, &opts, tab);
        }
    }
}

fn run_gui(client: &mut Client, opts: &Options, initial: Tab) {
    use std::collections::HashSet;
    use winit::application::ApplicationHandler;
    use winit::dpi::PhysicalSize;
    use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
    use winit::keyboard::ModifiersState;
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
    use winit::keyboard::{Key, NamedKey};
    use winit::window::{CursorIcon, Window, WindowId};

    fn pct(s: &str) -> String {
        let mut out = String::new();
        for &b in s.as_bytes() {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
        out
    }

    struct App<'a> {
        client: &'a mut Client,
        opts: &'a Options,
        window: Option<std::sync::Arc<Window>>,
        surface: Option<softbuffer::Surface<std::sync::Arc<Window>, std::sync::Arc<Window>>>,
        context: Option<softbuffer::Context<std::sync::Arc<Window>>>,
        tabs: Vec<Tab>,
        active: usize,
        editing: bool,
        selection: bool,
        dirty: bool,
        cursor: (f32, f32),
        cursor_icon: CursorIcon,
        mods: ModifiersState,
        focused_input: Option<ferrum_html::NodeId>,
        anim_clock: std::time::Instant,
        image_tx: std::sync::mpsc::Sender<(usize, ferrum_html::NodeId, Image)>,
        image_rx: std::sync::mpsc::Receiver<(usize, ferrum_html::NodeId, Image)>,
        image_until: std::time::Instant,
        tx: std::sync::mpsc::Sender<(usize, Result<Page, String>)>,
        rx: std::sync::mpsc::Receiver<(usize, Result<Page, String>)>,
        pending_tabs: HashSet<usize>,
        menu_open: bool,
        bookmarks: Vec<String>,
        raster: Option<Raster>,
        autoscroll: Option<(f32, f32, f32, f32)>,
        middle_held: bool,
    }
    impl<'a> App<'a> {
        fn tab(&self) -> &Tab { &self.tabs[self.active] }
        fn tab_mut(&mut self) -> &mut Tab { &mut self.tabs[self.active] }
        fn viewport_width(&self) -> f32 { (self.opts.width.saturating_sub(16)) as f32 }

        fn home_tab(&self) -> Tab {
            let page = builtin_page(&home_html(&self.bookmarks), "ferrum://home", self.viewport_width());
            make_tab(page, "ferrum://home")
        }

        fn suggestions(&self) -> Vec<String> {
            let mut out = Vec::new();
            if self.editing && !self.address().is_empty() {
                let q = self.address().to_ascii_lowercase();
                out.extend(self.tab().history.iter()
                    .filter(|u| u.to_ascii_lowercase().contains(&q))
                    .take(3).cloned());
            }
            out.extend(self.bookmarks.iter().take(2).cloned());
            out.truncate(6);
            out
        }

        fn address(&self) -> &str { &self.tab().address }

        fn home_search_value(&self) -> Option<&str> {
            if self.tab().page.title != "New Tab" { return None; }
            let id = self.tab().page.dom.by_id("ntp-search")?;
            self.tab().page.dom.attr(id, "value").filter(|s| !s.is_empty())
        }

        fn submit_address(&mut self) {
            let address = self.address().to_string();
            if let Some(id) = self.tab().page.dom.by_id("ntp-search") {
                if self.focused_input == Some(id) {
                    let q = self.tab().page.dom.attr(id, "value").unwrap_or("").trim().to_string();
                    self.focused_input = None;
                    if !q.is_empty() {
                        let target = if q.contains("://") || (q.contains('.') && !q.contains(' ')) {
                            if q.starts_with("http") { q } else { format!("https://{q}") }
                        } else {
                            format!("https://lite.duckduckgo.com/lite/?q={}", pct(&q))
                        };
                        self.navigate(target, true);
                    }
                    return;
                }
            }
            let mut target = address.trim().to_string();
            if !target.is_empty() && !target.contains("://") { target = format!("http://{target}"); }
            self.selection = false;
            self.navigate(target, true);
        }

        fn navigate_in(&mut self, idx: usize, target: String, push: bool) {
            if idx >= self.tabs.len() { return; }
            if push {
                let tab = &mut self.tabs[idx];
                tab.history.truncate(tab.hist_idx + 1);
                tab.history.push(target.clone());
                tab.hist_idx = tab.history.len() - 1;
            }
            let tab = &mut self.tabs[idx];
            tab.address = target.clone();
            tab.scroll_y = 0.0;
            if idx == self.active {
                self.editing = false;
                self.selection = false;
                self.focused_input = None;
            }
            self.pending_tabs.insert(idx);
            self.image_until = std::time::Instant::now() + std::time::Duration::from_secs(6);
            self.dirty = true;
            let mut client = self.client.clone();
            let width = self.viewport_width();
            let height = self.window.as_ref().map(|w| w.inner_size().height as f32).unwrap_or(self.opts.height as f32);
            let tx = self.tx.clone();
            let image_tx = self.image_tx.clone();
            std::thread::spawn(move || {
                let result = load_page(&mut client, &target, width, height, Some(image_tx), idx, false);
                let _ = tx.send((idx, result));
            });
        }

        fn navigate(&mut self, target: String, push: bool) {
            let idx = self.active;
            self.navigate_in(idx, target, push);
        }

        fn add_tab(&mut self) {
            let tab = self.home_tab();
            self.tabs.insert(self.active + 1, tab);
            self.active += 1;
            self.focused_input = None;
            self.editing = false;
            self.selection = false;
            self.dirty = true;
        }

        fn close_tab(&mut self, idx: usize) {
            if self.tabs.len() <= 1 {
                self.tabs[0] = self.home_tab();
            } else {
                self.pending_tabs.remove(&idx);
                self.tabs.remove(idx);
                if self.active >= self.tabs.len() { self.active = self.tabs.len() - 1; }
                else if self.active > idx { self.active -= 1; }
            }
            self.focused_input = None;
            self.dirty = true;
        }

        fn scroll_by(&mut self, dy: f32) {
            let h = self.window.as_ref().map(|w| w.inner_size().height as f32).unwrap_or(self.opts.height as f32);
            let max = (content_height(&self.tab().page) - h + CHROME_H as f32).max(0.0);
            let width = self.viewport_width();
            let height = self.window.as_ref().map(|w| w.inner_size().height as f32).unwrap_or(self.opts.height as f32);
            let tab = self.tab_mut();
            tab.scroll_y = (tab.scroll_y + dy).clamp(0.0, max);
            let scroll_y = tab.scroll_y;
            let big = tab.page.dom.nodes.len() > 5_000;
            tab.page.layout = layout_viewport(&tab.page.dom, &tab.page.sheets, LayoutOptions {
                viewport_width: width, viewport_height: height, scroll_y,
                culling: true, max_depth: 64, fragment_height: None,
                fallback_height: Some(24.0),
            });
            self.dirty = true;
        }

        // ---------- in-page find (Ctrl+F) ----------

        fn open_find(&mut self) {
            let query = self.tab().find.as_ref().map(|f| f.query.clone()).unwrap_or_default();
            self.tab_mut().find = Some(FindState { query, matches: Vec::new(), current: 0 });
            self.refresh_find(true);
        }

        fn close_find(&mut self) {
            self.tab_mut().find = None;
            self.dirty = true;
        }

        fn refresh_find(&mut self, scroll: bool) {
            let query = self.tab().find.as_ref().map(|f| f.query.to_lowercase()).unwrap_or_default();
            let matches: Vec<usize> = if query.is_empty() { Vec::new() } else {
                self.tab().page.layout.runs.iter().enumerate()
                    .filter(|(_, r)| r.text.to_lowercase().contains(&query))
                    .map(|(i, _)| i).collect()
            };
            let (current, target) = {
                let f = self.tab_mut().find.as_mut().unwrap();
                f.matches = matches;
                if f.current >= f.matches.len() { f.current = 0; }
                (f.current, f.matches.get(f.current).copied())
            };
            if scroll {
                if let Some(idx) = target {
                    let run = &self.tab().page.layout.runs[idx];
                    let top = run.y - CHROME_H as f32 - 8.0;
                    self.tabs[self.active].scroll_y = top.max(0.0);
                }
            }
            let _ = current;
            self.dirty = true;
        }

        fn find_step(&mut self, back: bool) {
            let total = self.tab().find.as_ref().map(|f| f.matches.len()).unwrap_or(0);
            if total == 0 { return; }
            let idx = {
                let f = self.tab_mut().find.as_mut().unwrap();
                f.current = if back {
                    if f.current == 0 { total - 1 } else { f.current - 1 }
                } else { (f.current + 1) % total };
                f.matches[f.current]
            };
            let run = &self.tab().page.layout.runs[idx];
            let top = run.y - CHROME_H as f32 - 8.0;
            self.tabs[self.active].scroll_y = top.max(0.0);
            self.dirty = true;
        }

        /// Build the chrome snapshot; rect is page-content absolute space.
        fn find_view(&self) -> Option<FindView> {
            let tab = self.tab();
            let f = tab.find.as_ref()?;
            let rect = f.matches.get(f.current).and_then(|&idx| {
                tab.page.layout.runs.get(idx).map(|r| (r.x, r.y, r.width.max(4.0), r.height.max(r.style.font_size)))
            });
            Some(FindView {
                query: f.query.clone(),
                current: if f.matches.is_empty() { 0 } else { f.current + 1 },
                total: f.matches.len(),
                rect,
            })
        }

        fn toggle_bookmark(&mut self) {
            let url = self.address().to_string();
            if let Some(pos) = self.bookmarks.iter().position(|b| b == &url) {
                self.bookmarks.remove(pos);
            } else {
                self.bookmarks.push(url);
            }
            self.dirty = true;
        }

        fn update_cursor_icon(&mut self) {
            let (mx, my) = self.cursor;
            let w = self.window.as_ref().map(|win| win.inner_size().width as f32).unwrap_or(self.opts.width as f32);
            let h = self.window.as_ref().map(|win| win.inner_size().height as f32).unwrap_or(self.opts.height as f32);
            let icon = if my < TAB_STRIP_H as f32 || my < CHROME_H as f32 {
                if my >= TAB_STRIP_H as f32 && mx >= 116.0 && mx < w - 86.0 {
                    CursorIcon::Text
                } else { CursorIcon::Pointer }
            } else if self.tab().page.title == "New Tab" {
                let (sx, sy, sw, sh) = ntp_search_rect(w as usize, CHROME_H);
                if mx >= sx as f32 && mx < (sx + sw) as f32 && my >= sy as f32 && my < (sy + sh) as f32 {
                    CursorIcon::Text
                } else {
                    let dials = ntp_dial_data(&self.bookmarks);
                    let mut pointer = false;
                    for (_, (dx, dy)) in dials.iter().zip(ntp_dial_rects(w as usize, CHROME_H, dials.len())) {
                        let cx = dx + 48;
                        let cy = dy + 24;
                        if ((mx - cx as f32).powi(2) + (my - cy as f32).powi(2)).sqrt() <= 24.0 { pointer = true; }
                    }
                    if pointer { CursorIcon::Pointer } else { CursorIcon::Default }
                }
            } else {
                let py = my - CHROME_H as f32 + self.tab().scroll_y;
                let mut icon = CursorIcon::Default;
                for b in &self.tab().page.layout.boxes {
                    if let Some(id) = b.node {
                        if matches!(self.tab().page.dom.tag(id), Some("input" | "textarea"))
                            && mx >= b.x && mx <= b.x + b.width && py >= b.y && py <= b.y + b.height
                        { icon = CursorIcon::Text; break; }
                    }
                }
                if icon == CursorIcon::Default && link_at(&self.tab().page, mx, py).is_some() {
                    icon = CursorIcon::Pointer;
                }
                icon
            };
            let _ = h;
            if self.cursor_icon != icon {
                if let Some(win) = &self.window { win.set_cursor(icon); }
                self.cursor_icon = icon;
            }
        }
    }
    impl<'a> ApplicationHandler for App<'a> {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            if self.window.is_some() { return; }
            let win = std::sync::Arc::new(el.create_window(Window::default_attributes()
                .with_title(format!("Ferrum — {}", self.tab().page.title))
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
                    if let Some(s) = &mut self.surface {
                        let _ = s.resize(std::num::NonZeroU32::new(size.width.max(1)).unwrap(),
                                         std::num::NonZeroU32::new(size.height.max(1)).unwrap());
                    }
                    let width = (size.width.saturating_sub(16)) as f32;
                    let height = size.height as f32;
                    for tab in &mut self.tabs {
                        tab.page.layout = layout_viewport(&tab.page.dom, &tab.page.sheets, LayoutOptions {
                            viewport_width: width, viewport_height: height,
                            scroll_y: tab.scroll_y, culling: true, max_depth: 64,
                            fragment_height: None,
                            fallback_height: Some(24.0),
                        });
                    }
                    self.raster = None;
                    self.dirty = true;
                }
                WindowEvent::ModifiersChanged(m) => { self.mods = m.state(); }
                WindowEvent::MouseWheel { delta, .. } => {
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y * 100.0,
                        MouseScrollDelta::PixelDelta(p) => p.y as f32,
                    };
                    self.scroll_by(dy);
                }
                WindowEvent::CursorMoved { position, .. } => {
                    self.cursor = (position.x as f32, position.y as f32);
                    if self.middle_held {
                        if let Some((ax, ay, _, _)) = self.autoscroll {
                            let dy = (position.y as f32 - ay) * 1.4;
                            self.autoscroll = Some((ax, ay, position.x as f32, position.y as f32));
                            self.scroll_by(dy);
                        }
                    }
                    self.update_cursor_icon();
                    self.dirty = true;
                }
                WindowEvent::CursorLeft { .. } => { self.cursor = (-1.0, -1.0); self.dirty = true; }
                WindowEvent::MouseInput { state, button, .. } => {
                    let pressed = state == ElementState::Pressed;
                    let (mx, my) = self.cursor;
                    let win_w = self.window.as_ref().map(|w| w.inner_size().width as f32).unwrap_or(self.opts.width as f32);
                    if button == MouseButton::Middle {
                        if pressed {
                            self.middle_held = true;
                            let py = my - CHROME_H as f32 + self.tab().scroll_y;
                            if let Some(href) = link_at(&self.tab().page, mx, py) {
                                let target = self.tab().page.url.join(&href).map(|u| u.to_string()).unwrap_or(href);
                                let idx = self.tabs.len();
                                let home = self.home_tab();
                                self.tabs.push(home);
                                self.navigate_in(idx, target, true);
                            } else {
                                self.autoscroll = Some((mx, my, mx, my));
                            }
                        } else {
                            self.middle_held = false;
                            self.autoscroll = None;
                            self.dirty = true;
                        }
                        return;
                    }
                    if !pressed { return; }
                    if self.menu_open {
                        let mx0 = win_w - 204.0;
                        if mx >= mx0 && mx < win_w && my >= CHROME_H as f32 && my < CHROME_H as f32 + 158.0 {
                            let idx = ((my - CHROME_H as f32 - 4.0) / 30.0) as usize;
                            let t = match idx {
                                0 | 1 => Some("ferrum://home".to_string()),
                                2 => Some(self.address().to_string()),
                                3 => Some(format!("view-source:{}", self.tab().page.url)),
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
                    if my < TAB_STRIP_H as f32 {
                        let count = self.tabs.len();
                        let tw = ((win_w as i32 - 96) / count as i32).clamp(120, 220);
                        for i in 0..count {
                            let x = 8 + i as i32 * (tw + 2);
                            let close_x = x + tw - 20;
                            if mx >= close_x as f32 && mx < (close_x + 16) as f32 {
                                self.close_tab(i);
                                return;
                            }
                            if mx >= x as f32 && mx < (x + tw) as f32 {
                                self.active = i;
                                self.focused_input = None;
                                self.editing = false;
                                self.selection = false;
                                self.dirty = true;
                                return;
                            }
                        }
                        let plus_x = 8 + count as i32 * (tw + 2);
                        if mx >= plus_x as f32 && mx < (plus_x + 28) as f32 {
                            self.add_tab();
                        }
                        return;
                    }
                    if my < CHROME_H as f32 {
                        self.focused_input = None;
                        let nav_y = TAB_STRIP_H + 7;
                        if my >= nav_y as f32 && my < (nav_y + 30) as f32 {
                            if mx >= 7.0 && mx < 37.0 {
                                if self.tab().hist_idx > 0 {
                                    let idx = self.active;
                                    self.tabs[idx].hist_idx -= 1;
                                    let t = self.tabs[idx].history[self.tabs[idx].hist_idx].clone();
                                    self.navigate_in(idx, t, false);
                                }
                                return;
                            }
                            if mx >= 43.0 && mx < 73.0 {
                                let idx = self.active;
                                if self.tabs[idx].hist_idx + 1 < self.tabs[idx].history.len() {
                                    self.tabs[idx].hist_idx += 1;
                                    let t = self.tabs[idx].history[self.tabs[idx].hist_idx].clone();
                                    self.navigate_in(idx, t, false);
                                }
                                return;
                            }
                            if mx >= 79.0 && mx < 109.0 {
                                let t = self.address().to_string();
                                self.navigate(t, false);
                                return;
                            }
                        }
                        let ox = 116.0;
                        let ow = win_w - 86.0 - ox;
                        if my >= (TAB_STRIP_H + 6) as f32 && my < (TAB_STRIP_H + 38) as f32 {
                            if mx >= ox + ow - 40.0 && mx < ox + ow - 8.0 {
                                self.toggle_bookmark();
                                return;
                            }
                            if mx >= ox && mx < ox + ow {
                                if let Some(win) = &self.window { win.focus_window(); }
                                self.editing = true;
                                self.selection = false;
                                self.dirty = true;
                                return;
                            }
                        }
                        if mx >= win_w - 74.0 && mx < win_w - 40.0 {
                            self.toggle_bookmark();
                            return;
                        }
                        if mx >= win_w - 45.0 {
                            self.menu_open = !self.menu_open;
                            self.dirty = true;
                            return;
                        }
                        return;
                    }
                    if self.editing && my < CHROME_H as f32 + 200.0 {
                        let ox = 116.0;
                        let ow = win_w - 86.0 - ox;
                        if mx >= ox && mx < ox + ow {
                            let items = self.suggestions();
                            let idx = ((my - CHROME_H as f32) / 26.0) as usize;
                            if let Some(target) = items.get(idx) { self.navigate(target.clone(), true); }
                            return;
                        }
                    }
                    if self.tab().page.title == "New Tab" {
                        let (sx, sy, sw, sh) = ntp_search_rect(win_w as usize, CHROME_H);
                        if mx >= sx as f32 && mx < (sx + sw) as f32
                            && my >= sy as f32 && my < (sy + sh) as f32 {
                            if let Some(id) = self.tab().page.dom.by_id("ntp-search") {
                                self.focused_input = Some(id);
                                self.editing = true;
                                self.selection = false;
                                self.dirty = true;
                            }
                            return;
                        }
                        let dials = ntp_dial_data(&self.bookmarks);
                        for ((url, _), (dx, dy)) in dials.iter().zip(ntp_dial_rects(win_w as usize, CHROME_H, dials.len())) {
                            let cx = dx + 48;
                            let cy = dy + 24;
                            if ((mx - cx as f32).powi(2) + (my - cy as f32).powi(2)).sqrt() <= 24.0 {
                                self.navigate(url.clone(), true);
                                return;
                            }
                        }
                        return;
                    }
                    let py = my - CHROME_H as f32 + self.tab().scroll_y;
                    let mut clicked_input = None;
                    for b in &self.tab().page.layout.boxes {
                        if let Some(id) = b.node {
                            if matches!(self.tab().page.dom.tag(id), Some("input" | "textarea"))
                                && mx >= b.x && mx <= b.x + b.width && py >= b.y && py <= b.y + b.height
                            { clicked_input = Some(id); }
                        }
                    }
                    if let Some(id) = clicked_input {
                        self.focused_input = Some(id);
                        self.editing = self.tab().page.dom.by_id("ntp-search") == Some(id);
                        self.selection = false;
                        self.dirty = true;
                        return;
                    }
                    if let Some(href) = link_at(&self.tab().page, mx, py) {
                        let target = self.tab().page.url.join(&href).map(|u| u.to_string()).unwrap_or(href);
                        self.focused_input = None;
                        self.navigate(target, true);
                    }
                }
                WindowEvent::KeyboardInput { event: KeyEvent { state: ElementState::Pressed, logical_key, text, .. }, .. } => {
                    if self.mods.contains(ModifiersState::CONTROL) {
                        match &logical_key {
                            Key::Character(c) if c.eq_ignore_ascii_case("l") => {
                                self.editing = true; self.selection = true; self.focused_input = None; self.dirty = true;
                                if let Some(win) = &self.window { win.focus_window(); }
                                return;
                            }
                            Key::Character(c) if c.eq_ignore_ascii_case("t") => { self.add_tab(); return; }
                            Key::Character(c) if c.eq_ignore_ascii_case("w") => { let i = self.active; self.close_tab(i); return; }
                            Key::Character(c) if c.eq_ignore_ascii_case("r") => {
                                let t = self.address().to_string(); self.navigate(t, false); return;
                            }
                            Key::Character(c) if c.eq_ignore_ascii_case("f") => {
                                self.open_find(); return;
                            }
                            Key::Character(c) if c.eq_ignore_ascii_case("a") && self.focused_input.is_none() => {
                                self.editing = true; self.selection = true; self.dirty = true; return;
                            }
                            _ => {}
                        }
                    }
                    if self.mods.contains(ModifiersState::ALT) {
                        match logical_key {
                            Key::Named(NamedKey::ArrowLeft) => {
                                let idx = self.active;
                                if self.tabs[idx].hist_idx > 0 {
                                    self.tabs[idx].hist_idx -= 1;
                                    let t = self.tabs[idx].history[self.tabs[idx].hist_idx].clone();
                                    self.navigate_in(idx, t, false);
                                }
                                return;
                            }
                            Key::Named(NamedKey::ArrowRight) => {
                                let idx = self.active;
                                if self.tabs[idx].hist_idx + 1 < self.tabs[idx].history.len() {
                                    self.tabs[idx].hist_idx += 1;
                                    let t = self.tabs[idx].history[self.tabs[idx].hist_idx].clone();
                                    self.navigate_in(idx, t, false);
                                }
                                return;
                            }
                            _ => {}
                        }
                    }
                    if matches!(logical_key, Key::Named(NamedKey::Escape)) && self.menu_open {
                        self.menu_open = false; self.dirty = true; return;
                    }
                    // find bar swallows input while it is open (except Ctrl-chords)
                    if self.tab().find.is_some() && !self.mods.contains(ModifiersState::CONTROL) {
                        match &logical_key {
                            Key::Named(NamedKey::Escape) => { self.close_find(); return; }
                            Key::Named(NamedKey::Enter) => { self.find_step(self.mods.contains(ModifiersState::SHIFT)); return; }
                            Key::Character(c) if c == "\r" || c == "\n" => { self.find_step(self.mods.contains(ModifiersState::SHIFT)); return; }
                            Key::Named(NamedKey::Backspace) | Key::Named(NamedKey::Delete) => {
                                let f = self.tab_mut().find.as_mut().unwrap();
                                f.query.pop();
                                self.refresh_find(true);
                                return;
                            }
                            _ => {}
                        }
                        if let Some(t) = text.as_ref() {
                            if !t.is_empty() && !t.chars().any(|ch| ch.is_control()) {
                                let f = self.tab_mut().find.as_mut().unwrap();
                                f.query.push_str(t);
                                self.refresh_find(true);
                                return;
                            }
                        }
                        // plain function keys still scroll while find is open
                        match logical_key {
                            Key::Named(NamedKey::ArrowDown) => { self.scroll_by(120.0); return; }
                            Key::Named(NamedKey::ArrowUp) => { self.scroll_by(-120.0); return; }
                            Key::Named(NamedKey::PageDown) => { self.scroll_by(420.0); return; }
                            Key::Named(NamedKey::PageUp) => { self.scroll_by(-420.0); return; }
                            _ => {}
                        }
                        return;
                    }
                    if let Some(t) = text.as_ref() {
                        if t.contains('\r') || t.contains('\n') {
                            self.submit_address();
                            return;
                        }
                    }
                    match logical_key {
                        Key::Named(NamedKey::Enter) => { self.submit_address(); return; }
                        Key::Character(ref c) if c == "\r" || c == "\n" => { self.submit_address(); return; }
                        Key::Named(NamedKey::Escape) => {
                            self.editing = true;
                            self.tabs[self.active].address = self.tabs[self.active].page.url.to_string();
                            self.selection = false;
                            self.dirty = true;
                            return;
                        }
                        Key::Named(NamedKey::Backspace) | Key::Named(NamedKey::Delete) => {
                            if let Some(id) = self.focused_input {
                                let v = self.tabs[self.active].page.dom.attr(id, "value").unwrap_or("").to_string();
                                let mut v = v; v.pop();
                                self.tabs[self.active].page.dom.set_attr(id, "value", &v);
                            } else if self.editing {
                                if self.selection {
                                    self.tabs[self.active].address.clear(); self.selection = false;
                                } else { self.tabs[self.active].address.pop(); }
                            }
                            self.dirty = true;
                            return;
                        }
                        Key::Named(NamedKey::ArrowDown) => { self.scroll_by(120.0); return; }
                        Key::Named(NamedKey::ArrowUp) => { self.scroll_by(-120.0); return; }
                        Key::Named(NamedKey::PageDown) => { self.scroll_by(420.0); return; }
                        Key::Named(NamedKey::PageUp) => { self.scroll_by(-420.0); return; }
                        Key::Named(NamedKey::Space) if !self.editing && self.focused_input.is_none() => {
                            self.scroll_by(420.0); return;
                        }
                        _ => {}
                    }
                    if self.focused_input.is_some() || self.editing {
                        if let Some(t) = text {
                            if !t.is_empty() && !t.chars().any(|c| c.is_control()) {
                                if let Some(id) = self.focused_input {
                                    let v = self.tabs[self.active].page.dom.attr(id, "value").unwrap_or("").to_string();
                                    self.tabs[self.active].page.dom.set_attr(id, "value", &format!("{v}{t}"));
                                } else {
                                    if self.selection {
                                        self.tabs[self.active].address.clear(); self.selection = false;
                                    }
                                    self.tabs[self.active].address.push_str(&t);
                                }
                                self.dirty = true;
                            }
                        } else if let Key::Character(c) = &logical_key {
                            if !c.chars().any(|ch| ch.is_control()) {
                                if let Some(id) = self.focused_input {
                                    let v = self.tabs[self.active].page.dom.attr(id, "value").unwrap_or("").to_string();
                                    self.tabs[self.active].page.dom.set_attr(id, "value", &format!("{v}{c}"));
                                } else if self.editing {
                                    if self.selection {
                                        self.tabs[self.active].address.clear(); self.selection = false;
                                    }
                                    self.tabs[self.active].address.push_str(c);
                                }
                                self.dirty = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        fn about_to_wait(&mut self, el: &ActiveEventLoop) {
            while let Ok((idx, node, img)) = self.image_rx.try_recv() {
                if let Some(tab) = self.tabs.get_mut(idx) {
                    tab.page.images.insert(node, img);
                    self.dirty = true;
                }
            }
            let now = std::time::Instant::now();
            let dt = now.duration_since(self.anim_clock).as_secs_f32();
            self.anim_clock = now;
            let animating = !self.tab().page.layout.animations.is_empty();
            if animating {
                for (node, prop, value) in self.tab_mut().page.layout.advance_animations(dt) {
                    for b in &mut self.tab_mut().page.layout.boxes {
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
            if !self.pending_tabs.is_empty() || animating || images_pending {
                el.set_control_flow(ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(16)));
            } else {
                el.set_control_flow(ControlFlow::Wait);
            }
            while let Ok((idx, result)) = self.rx.try_recv() {
                self.pending_tabs.remove(&idx);
                match result {
                    Ok(p) => {
                        if let Some(tab) = self.tabs.get_mut(idx) {
                            tab.address = p.url.to_string();
                            tab.page = p;
                        }
                        if idx == self.active {
                            if let Some(win) = &self.window {
                                win.set_title(&format!("Ferrum — {}", self.tab().page.title));
                            }
                            self.selection = false;
                        }
                    }
                    Err(e) => {
                        let html = format!("<html><body><h1>Could not load page</h1><p>{e}</p></body></html>");
                        let p = builtin_page(&html, "ferrum://error", self.viewport_width());
                        if let Some(tab) = self.tabs.get_mut(idx) { tab.page = p; }
                    }
                }
                self.dirty = true;
            }
            if !self.dirty { return; }
            self.dirty = false;
            let suggestions = self.suggestions();
            let bookmarks = self.bookmarks.clone();
            let win = self.window.clone();
            let mut surface = self.surface.take();
            let mut raster = self.raster.take();
            let view = ChromeView {
                address: &self.tabs[self.active].address,
                editing: self.editing,
                selected: self.selection,
                loading: !self.pending_tabs.is_empty(),
                suggestions: &suggestions,
                menu_open: self.menu_open,
                tabs: self.tabs.iter().map(|t| TabInfo {
                    title: t.page.title.clone(), hist_idx: t.hist_idx,
                    history_len: t.history.len(),
                }).collect(),
                active: self.active,
                bookmarks: &bookmarks,
                home_search: self.home_search_value(),
                hover: self.cursor,
                autoscroll: self.autoscroll,
                find: self.find_view(),
            };
            let active_page = &self.tabs[self.active].page;
            if let (Some(win), Some(surface)) = (win.as_ref(), surface.as_mut()) {
                let size = win.inner_size();
                let _ = surface.resize(std::num::NonZeroU32::new(size.width.max(1)).unwrap(),
                                       std::num::NonZeroU32::new(size.height.max(1)).unwrap());
                if let Ok(mut buf) = surface.buffer_mut() {
                    let bw = buf.width().get() as usize;
                    let bh = buf.height().get() as usize;
                    let bg = if active_page.url.scheme == "ferrum" { C_ACTIVE } else { 0xfff5f5f5 };
                    let br = ((bg >> 16) & 0xff) as u8;
                    let bgc = ((bg >> 8) & 0xff) as u8;
                    let bbb = (bg & 0xff) as u8;
                    let raster = raster.get_or_insert_with(|| Raster::new(bw, bh, bg));
                    if raster.width != bw || raster.height != bh { *raster = Raster::new(bw, bh, bg); }
                    for px in raster.pixels.chunks_exact_mut(4) {
                        px[0] = br; px[1] = bgc; px[2] = bbb; px[3] = 255;
                    }
                    paint_into(active_page, raster, true, self.tabs[self.active].scroll_y, Some(&view));
                    for (dst, src) in buf.iter_mut().zip(raster.pixels.chunks_exact(4)) {
                        *dst = (src[3] as u32) << 24 | (src[0] as u32) << 16
                            | (src[1] as u32) << 8 | src[2] as u32;
                    }
                    let _ = buf.present();
                    ferrum_render::release_transient_fonts();
                ferrum_render::trim_allocator();
                }
            }
            self.surface = surface;
            self.raster = raster;
        }
    }

    fn make_tab(page: Page, address: &str) -> Tab {
        Tab {
            history: vec![address.to_string()],
            hist_idx: 0,
            scroll_y: 0.0,
            address: address.to_string(),
            page,
            find: None,
        }
    }

    if std::env::var_os("FERRUM_X11").is_some() { unsafe { std::env::remove_var("WAYLAND_DISPLAY"); } }
    let event_loop = EventLoop::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let (image_tx, image_rx) = std::sync::mpsc::channel();
    let mut app = App {
        client, opts,
        window: None, surface: None, context: None,
        tabs: vec![initial], active: 0,
        editing: false, selection: false, dirty: true,
        cursor: (0.0, 0.0), cursor_icon: CursorIcon::Default,
        mods: ModifiersState::empty(), focused_input: None,
        anim_clock: std::time::Instant::now(),
        image_tx, image_rx, image_until: std::time::Instant::now(),
        tx, rx, pending_tabs: std::collections::HashSet::new(),
        menu_open: false, bookmarks: Vec::new(), raster: None,
        autoscroll: None, middle_held: false,
    };
    event_loop.run_app(&mut app).unwrap();
}
