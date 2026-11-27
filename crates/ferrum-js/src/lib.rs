//! Small JavaScript engine written from scratch: lexer → Pratt parser → tree-walking interpreter.
//!
//! Supports variables, closures, objects, arrays, control flow, exceptions,
//! DOM bindings, events and a useful subset of the standard library.

pub mod ast;
pub mod interp;
pub mod lexer;
pub mod parser;
pub mod regex;

pub use ast::{Expr, Stmt};
pub use interp::{Interp, Value, to_num, to_string, truthy};
pub use parser::parse;

#[cfg(test)]
mod tests {
    use super::*;
    fn run(code: &str) -> String { run_html("<html><body></body></html>", code) }
    fn run_html(html: &str, code: &str) -> String {
        let mut it = Interp::new(ferrum_html::parse(html), Vec::new(), "http://localhost/".into());
        it.run_scripts(&[(code.into(), String::new())]).unwrap();
        it.logs.join("\n")
    }
    fn run_with_timers(html: &str, code: &str) -> Interp {
        let mut it = Interp::new(ferrum_html::parse(html), Vec::new(), "http://localhost/".into());
        it.run_scripts(&[(code.into(), String::new())]).unwrap();
        it.run_timers();
        it
    }
    impl Interp {
        fn animations_seen_for_test(&self) -> String {
            let value = self.global_value("seen").unwrap_or(Value::Undefined);
            let Value::Object(o) = value else { return String::new() };
            let b = o.borrow();
            let n = to_num(b.props.get("length").unwrap_or(&Value::Num(0.0))) as usize;
            (0..n).map(|i| to_string(b.props.get(&i.to_string()).unwrap_or(&Value::Undefined))).collect::<Vec<_>>().join(",")
        }
    }
    #[test]
    fn arithmetic_and_control_flow() {
        assert_eq!(run("let s=0; for(let i=0;i<5;i++){ s+=i; } console.log(s);"), "log: 10");
        assert_eq!(run("console.log(2**10, 7%4, 1<2 && 3>2);"), "log: 1024 3 true");
    }
    #[test]
    fn functions_and_closures() {
        assert_eq!(run("function mk(x){ return function(y){ return x+y; }; } let f=mk(3); console.log(f(4));"), "log: 7");
    }
    #[test]
    fn objects_and_arrays() {
        assert_eq!(run("let a=[1,2,3]; a.push(4); console.log(a.join('-'), a[2], a.length);"), "log: 1-2-3-4 3 4");
    }
    #[test]
    fn dom_bindings() {
        let mut it = Interp::new(ferrum_html::parse("<html><body><div id='x'>a</div></body></html>"), Vec::new(), "http://localhost/".into());
        it.run_scripts(&[("let e=document.getElementById('x'); e.textContent='hi'; e.style.color='red'; e.addEventListener('click', function(){ console.log('clicked'); }); console.log(e.textContent);".into(), String::new())]).unwrap();
        let id = it.dom.by_id("x").unwrap();
        assert_eq!(it.dom.text_content(id), "hi");
        assert_eq!(it.dom.attr(id, "style"), Some("color:red"));
        it.dispatch(id, "click").unwrap();
        assert_eq!(it.logs, vec!["log: hi", "log: clicked"]);
    }
    #[test]
    fn for_of_and_json() {
        assert_eq!(run("let s=0; for (const x of [1,2,3]) s+=x; console.log(s);"), "log: 6");
        assert_eq!(run("console.log(JSON.stringify({a:1,b:[2,3]}));"), "log: {\"a\":1,\"b\":[2,3]}");
        assert_eq!(run("console.log(Array.isArray([1]), Array.isArray({}));"), "log: true false");
    }
    #[test]
    fn storage_and_navigator() {
        assert_eq!(run("localStorage.setItem('k','v'); console.log(localStorage.getItem('k'), navigator.language, window.innerWidth);"), "log: v ru 1024");
        assert_eq!(run("document.cookie='a=1'; console.log(document.cookie);"), "log: a=1");
    }
    #[test]
    fn regex_literal_and_division() {
        assert_eq!(run("let r=/ab+c/i; console.log(10/2, 8/4);"), "log: 5 2");
        assert_eq!(run("let re=/[a-z]+/gi; console.log(typeof re, 9/3);"), "log: object 3");
    }
    #[test]
    fn regex_engine_js_surface() {
        assert_eq!(run("let m='hello world'.match(/w(orl)d/); console.log(m[0], m[1], m.index);"), "log: world orl 6");
        assert_eq!(run("console.log(/o+/g.exec('foo')[0], /x/.test('abc'));"), "log: oo false");
        assert_eq!(run("console.log('a1b22c'.replace(/\\d+/g, '#'));"), "log: a#b#c");
        assert_eq!(run("console.log('a,b;c'.split(/[,;]/).join('-'));"), "log: a-b-c");
        assert_eq!(run("console.log('Hello'.search(/ell/), 'aaa'.replace(/a/g, '$&$&'));"), "log: 1 aaaaaa");
        assert_eq!(run("let re=/a(b)/g; let s=''; s+=re.exec('ab xab')[0]+' '; s+=re.lastIndex; console.log(s.trim());"), "log: ab 2");
        assert_eq!(run("console.log('2024-11-27'.match(/(\\d+)-(\\d+)-(\\d+)/).slice(1).join('/'));"), "log: 2024/11/27");
        assert_eq!(run("let r=new RegExp('\\\\d+', 'g'); console.log(r.source, r.flags, r.test('abc123'));"), "log: \\d+ g true");
    }
    #[test]
    fn object_methods() {
        assert_eq!(run("let o={x:2, double(){return this.x*2}}; console.log(o.double());"), "log: 4");
    }
    #[test]
    fn array_iteration_methods() {
        assert_eq!(run("let a=[1,2,3]; let out=[]; a.forEach(x=>out.push(x*2)); console.log(out.join(','));"), "log: 2,4,6");
        assert_eq!(run("console.log([1,2,3].map(x=>x*x).join(','));"), "log: 1,4,9");
        assert_eq!(run("console.log([1,2,3,4].filter(x=>x%2===0).join(','));"), "log: 2,4");
        assert_eq!(run("console.log([1,2,3].reduce((a,b)=>a+b,10));"), "log: 16");
        assert_eq!(run("console.log([1,2,3].reduce((a,b)=>a+b));"), "log: 6");
        assert_eq!(run("console.log([1,2,3].some(x=>x>2), [1,2,3].every(x=>x>0), [1,2,3].find(x=>x>1));"), "log: true true 2");
        assert_eq!(run("console.log([1,2,3].includes(2), [1,2,3].includes(4), [1,2].keys().join(','));"), "log: true false 0,1");
    }

    #[test]
    fn object_number_math_and_promise() {
        assert_eq!(run("let o={b:2,a:1}; console.log(Object.keys(o).join(','), Object.values(o).join(','), JSON.stringify(Object.entries(o)));"),
            "log: a,b 1,2 [[\"a\",1],[\"b\",2]]");
        assert_eq!(run("console.log(Number.isFinite(3), Number.isFinite(NaN), Number.isInteger(3.5));"), "log: true false false");
        assert_eq!(run("console.log(Math.trunc(-2.7), Math.cbrt(27), Math.hypot(3,4), Math.log2(8), Math.log10(100));"), "log: -2 3 5 3 2");
        assert_eq!(run("Promise.resolve(4).then(x=>x+1).then(x=>console.log(x));"), "log: 5");
    }


    #[test]
    fn string_callbacks() {
        assert_eq!(run("console.log('a,b,c'.split(',', s=>s.toUpperCase()).join('-'));"), "log: a-,-b-,-c");
        assert_eq!(run("console.log('hello'.replace('l', (m,i)=>i));"), "log: he2lo");
    }

    #[test]
    fn dom_traversal_and_mutation_bindings() {
        let html = "<html><body><div id='p'><span id='c' class='z'>x</span><span id='d'>y</span></div><div id='e' data-user-id='7' data-x='y'></div></body></html>";
        let out = run_html(html, "let p=document.getElementById('p'); let c=document.getElementById('c'); \
            console.log(p.children.length, p.firstElementChild.id, p.lastElementChild.id, c.parentElement.id); \
            console.log(p.contains(c), c.closest('div').id, c.matches('span#c')); \
            let n=document.createElement('b'); n.id='n'; p.insertBefore(n, c); \
            console.log(p.children[1].id, p.childNodes.length); \
            p.replaceChild(document.createElement('i'), c); console.log(p.lastElementChild.tagName); \
            let copy=n.cloneNode(false); console.log(copy.id, copy===n); \
            console.log(p.getElementsByTagName('B').length, p.getElementsByClassName('z').length);");
        assert_eq!(out, "log: 2 c d p\nlog: true p true\nlog: c 3\nlog: SPAN\nlog: n false\nlog: 1 0");
        let out = run_html("<html><body><div id='e' data-user-id='7' data-x='y'></div></body></html>", "let e=document.getElementById('e'); console.log(e.dataset.userId, e.dataset.x); \
            e.classList.toggle('on', true); console.log(e.classList.contains('on')); e.classList.toggle('on', true); \
            console.log(e.classList.contains('on')); e.setAttributeNS('xlink','href','#y'); \
            console.log(e.getAttribute('xlink:href'));");
        assert_eq!(out, "log: 7 y\nlog: true\nlog: true\nlog: #y");
    }

    #[test]
    fn document_fragment_and_template_content() {
        let html = "<html><body><template id='t'><div id='inside'></div></template><div id='box'></div></body></html>";
        let out = run_html(html, "let t=document.getElementById('t'); let f=t.content; let box=document.getElementById('box'); \
            console.log(f.firstElementChild.id, box.children.length); box.appendChild(f); \
            console.log(box.children.length, box.firstElementChild.id); \
            let f2=document.createDocumentFragment(); let a=document.createElement('a'); a.id='a'; f2.appendChild(a); \
            box.appendChild(f2); console.log(box.children.length, box.lastElementChild.id);");
        assert_eq!(out, "log: inside 0\nlog: 1 inside\nlog: 2 a");
    }

    #[test]
    fn event_phases_and_propagation() {
        let html = "<html><body><div id='wrap'><span id='child'>x</span></div></body></html>";
        let out = run_html(html, "let child=document.getElementById('child'); let seen=[]; \
            document.addEventListener('click', e=>seen.push('doc-bubble:'+e.currentTarget.nodeName), false); \
            document.addEventListener('click', e=>seen.push('doc-capture:'+e.currentTarget.nodeName), true); \
            child.addEventListener('click', e=>{ seen.push('target:'+e.target.id+':'+e.currentTarget.id); e.stopPropagation(); }); \
            document.getElementById('wrap').addEventListener('click', e=>seen.push('wrap')); \
            child.click(); console.log(seen.join(','));");
        assert_eq!(out, "log: doc-capture:#document,target:child:child");
    }

    #[test]
    fn custom_event_detail_and_prevent_default() {
        let html = "<html><body><div id='wrap'><span id='child'>x</span></div></body></html>";
        let out = run_html(html, "let child=document.getElementById('child'); let got=[]; \
            child.addEventListener('ping', e=>{ got.push(e.type+':'+e.detail.x+':'+e.bubbles); e.preventDefault(); }); \
            let ok=child.dispatchEvent(new CustomEvent('ping',{detail:{x:42},bubbles:true})); \
            console.log(got.join(','), ok);");
        assert_eq!(out, "log: ping:42:true false");
    }


    #[test]
    fn computed_style_and_media_queries() {
        let html = "<html><body><div id='x' style='color:rgb(255,0,0);font-size:20px;display:block'></div></body></html>";
        let out = run_html(html, "let el=document.getElementById('x'); let cs=getComputedStyle(el); \
            console.log(cs.color, cs.fontSize, cs.display, typeof cs.width); \
            console.log(document.hidden, document.visibilityState); \
            console.log(matchMedia('(min-width: 800px)').matches, matchMedia('(max-width: 900px)').matches);");
        assert_eq!(out, "log: rgb(255, 0, 0) 20px block string\nlog: false visible\nlog: true false");
    }

    #[test]
    fn animation_frame_queue() {
        let it = run_with_timers("<html><body></body></html>",
            "let seen=[]; let id=requestAnimationFrame(t=>seen.push('cancelled')); cancelAnimationFrame(id); \
             requestAnimationFrame(t=>seen.push('frame')); setTimeout(()=>seen.push('timer'));");
        assert!(it.logs.is_empty());
        assert_eq!(it.animations_seen_for_test(), "frame,timer");
    }

    #[test]
    fn mutation_observer_records_and_callbacks() {
        let it = run_with_timers("<html><body><div id='x'></div></body></html>",
            "let el=document.getElementById('x'); let seen=[]; let mo=new MutationObserver(function(records){ \
             for(let r of records) seen.push(r.type+':'+(r.attributeName||'')); }); \
             mo.observe(el,{childList:true,attributes:true,characterData:true}); \
             el.setAttribute('data-a','1'); el.appendChild(document.createElement('span')); el.textContent='hi'; \
             ");
        assert!(it.logs.is_empty());
        assert_eq!(it.animations_seen_for_test(), "attributes:data-a,childList:,characterData:textContent");
    }

    #[test]
    fn extra_standard_library() {
        let out = run("console.log((3.14159).toFixed(2), 'ab'.padStart(4,'0'), 'hi'.at(-1), 'ab'.repeat(2)); \
            console.log([1,[2,3]].flat().join(','), [1,2,3].at(-1), Object.assign({}, {a:7}).a); \
            console.log(JSON.stringify(Object.fromEntries([['k',9]])));");
        assert_eq!(out, "log: 3.14 00ab i abab\nlog: 1,2,3 3 7\nlog: {\"k\":9}");
    }

    #[test]
    fn element_attribute_helpers() {
        let html = "<html><body><div id='x' data-a='1'><span id='s'></span></div></body></html>";
        let out = run_html(html, "let el=document.getElementById('x'); \
            console.log(el.hasAttribute('data-a'), el.toggleAttribute('hidden'), el.hasAttribute('hidden')); \
            el.setAttributeNS('xlink','href','#z'); console.log(el.getAttributeNS('xlink','href')); \
            el.removeAttribute('data-a'); console.log(el.hasAttribute('data-a')); \
            el.insertAdjacentHTML('afterbegin', '<b id=\"n\">n</b>'); \
            console.log(el.firstElementChild.id, el.outerHTML.indexOf('<b') >= 0);");
        assert_eq!(out, "log: true true true\nlog: #z\nlog: false\nlog: n true");
    }

    #[test]
    fn xpath_snapshot() {
        let html = "<html><body><div class='x' id='a'></div><section><div class='x' id='b'></div><span id='c'></span></section></body></html>";
        let out = run_html(html, "let r=document.evaluate('//div[@class=x]', document, null, 0, null); \
            console.log(r.snapshotLength, r.snapshotItem(0).id, r.iterateNext().id, r.iterateNext().id);");
        assert_eq!(out, "log: 2 a a b");
    }

    #[test]
    fn resize_observer_reports_content_rect() {
        let it = run_with_timers("<html><body><div id='x' style='width:30px;height:12px'></div></body></html>",
            "let seen=[]; new ResizeObserver(entries=>{ seen.push(entries[0].contentRect.width+':'+entries[0].contentRect.height); }).observe(document.getElementById('x'));");
        assert_eq!(it.animations_seen_for_test(), "30:12");
    }

    #[test]
    fn storage_events_fire_on_change() {
        let it = run_with_timers("<html><body></body></html>",
            "let seen=[]; window.addEventListener('storage', e=>seen.push(e.key+':'+e.oldValue+':'+e.newValue)); localStorage.setItem('k','v'); localStorage.setItem('k','w');");
        assert_eq!(it.animations_seen_for_test(), "k::v,k:v:w");
    }

    #[test]
    fn canvas_commands_are_recorded() {
        let mut it = Interp::new(ferrum_html::parse("<html><body><canvas id='c'></canvas></body></html>"), Vec::new(), "http://localhost/".into());
        it.run_scripts(&[("let ctx=document.getElementById('c').getContext('2d'); ctx.fillStyle='#ff0000'; ctx.fillRect(1,2,3,4); ctx.beginPath(); ctx.moveTo(0,0); ctx.lineTo(5,6); ctx.stroke(); ctx.beginPath(); ctx.arc(10,10,5,0,Math.PI*2); ctx.fill(); ctx.fillText('hi',7,8);".into(), String::new())]).unwrap();
        let commands = it.take_canvas_commands();
        assert_eq!(commands.len(), 10);
        assert!(matches!(commands[0].1, super::interp::CanvasCommand::SetFillStyle(_)));
        assert!(matches!(commands[1].1, super::interp::CanvasCommand::FillRect(1.0, 2.0, 3.0, 4.0)));
        assert!(matches!(commands[8].1, super::interp::CanvasCommand::Fill));
        assert!(matches!(commands.last().map(|c| &c.1), Some(super::interp::CanvasCommand::FillText(t, 7.0, 8.0)) if t == "hi"));
        assert!(commands.iter().all(|(node, _)| *node == it.dom.by_id("c").unwrap()));
    }

    #[test]
    fn optional_chaining_and_nullish_assignment() {
        let out = run("let o={a:{b:2}, f(){return 3}}; let nil=null; \
            console.log(o?.a?.b, nil?.a?.b, o?.['a']?.b, nil?.f?.()); \
            let a=null; a??=5; let b=0; b||=7; let c=1; c&&=9; let d=2; d??=8; \
            console.log(a,b,c,d);");
        assert_eq!(out, "log: 2 undefined 2 undefined\nlog: 5 7 9 2");
    }

    #[test]
    fn spread_and_rest() {
        let out = run("let a=[1,2]; let b=[...a,3]; \
            function f(x,...rest){ return x+':'+rest.join(','); } \
            let o={...{x:1,y:2}, z:3}; \
            console.log(b.join(','), f(1,2,3), Math.max(...a), o.x+o.y+o.z);");
        assert_eq!(out, "log: 1,2,3 1:2,3 2 6");
    }

    #[test]
    fn classes_extends_and_super() {
        let out = run("class A { constructor(x){ this.x=x; } get(){ return this.x; } static tag(){ return 'A'; } } \
            class B extends A { get(){ return super.get()*2; } } \
            let b=new B(4); console.log(b.x, b.get(), B.tag(), A.tag());");
        assert_eq!(out, "log: 4 8 A A");
    }

    #[test]
    fn destructuring_and_templates() {
        let out = run("const o={a:1,b:9,c:3}; const {a,b:ren=5,...rest}=o; \
            const arr=[10,20,30,40]; const [x,,z=99,...tail]=arr; \
            const name='world'; console.log(a,ren,z,tail.join(','),JSON.stringify(rest)); \
            console.log(`hello ${name} ${1+2}`);");
        assert_eq!(out, "log: 1 9 30 40 {\"c\":3}\nlog: hello world 3");
    }

    #[test]
    fn switch_async_and_catch_without_param() {
        let out = run("let v=2; switch(v){ case 1: console.log('one'); break; case 2: console.log('two'); default: console.log('fall'); } \
            async function f(){ return 7; } f().then(x=>console.log('async'+x)); \
            try { throw 'x'; } catch { console.log('caught'); }");
        assert_eq!(out, "log: two\nlog: fall\nlog: async7\nlog: caught");
    }

    #[test]
    fn generators_and_iterators() {
        let out = run("function* gen(){ yield 1; yield 2; yield 3; } \
            let it=gen(); console.log(it.next().value, it.next().value, it.next().done); \
            let seen=[]; for(let v of gen()) seen.push(v); console.log(seen.join(',')); \
            let arr=[4,5][Symbol.iterator](); console.log(arr.next().value, arr.next().value);");
        assert_eq!(out, "log: 1 2 false\nlog: 1,2,3\nlog: 4 5");
    }

    #[test]
    fn intl_number_format() {
        let out = run("console.log(new Intl.NumberFormat('en-US').format(1234567.5));");
        assert_eq!(out, "log: 1,234,567.50");
    }

    #[test]
    fn builtin_collections() {
        let out = run("let m=new Map(); m.set('a',1); m.set('b',2); m.set('a',3); \
            let it=m[Symbol.iterator](); console.log(it.next().value.join(':'), it.next().value.join(':')); \
            console.log(m.size, m.get('a'), m.has('b'), m.delete('b'), m.has('b')); \
            let seen=[]; m.forEach((v,k)=>seen.push(k+v)); console.log(seen.join(',')); \
            let s=new Set([1,2,2,3]); console.log(s.size, s.has(2), [...s].join(',')); \
            let wm=new WeakMap(); let k={}; wm.set(k,7); console.log(wm.get(k), wm.has(k)); \
            let ws=new WeakSet(); ws.add(k); console.log(ws.has(k)); m.clear(); console.log(m.size);");
        assert_eq!(out, "log: a:3 b:2\nlog: 2 3 true true false\nlog: a3\nlog: 3 true 1,2,3\nlog: 7 true\nlog: true\nlog: 0");
    }

    #[test]
    fn typed_arrays_and_binary() {
        let out = run("let a=new Uint8Array(3); a[0]=65; a[1]=66; a[2]=67; \
            console.log(a.length, a[0], a[1], a[2], a.buffer.byteLength); \
            let u=new Uint16Array(2); u.set([256,513]); console.log(u[0], u[1]); \
            let sub=u.subarray(1); console.log(sub.length, sub[0]); \
            let f=new Float32Array([1.5,2.5]); console.log(f[1]); \
            let i=new Int8Array([-1,2]); console.log(i[0]);");
        assert_eq!(out, "log: 3 65 66 67 3\nlog: 256 513\nlog: 1 513\nlog: 2.5\nlog: -1");
    }

    #[test]
    fn text_url_blob_apis() {
        let out = run("let enc=new TextEncoder(); let bytes=enc.encode('hi'); \
            console.log(new TextDecoder().decode(bytes), bytes[0], bytes[1]); \
            let u=new URL('https://example.com/a/b?q=1&x=2'); \
            console.log(u.protocol, u.host, u.pathname, u.search, u.searchParams.get('x')); \
            u.searchParams.set('x','9'); console.log(u.searchParams.toString()); \
            let b=new Blob(['ab','cd'],{type:'text/plain'}); b.text().then(t=>console.log(t, b.size, b.type));");
        assert_eq!(out, "log: hi 104 105\nlog: https: example.com /a/b ?q=1&x=2 2\nlog: q=1&x=9\nlog: abcd 4 text/plain");
    }

    #[test]
    fn event_target_abort_and_microtasks() {
        let it = run_with_timers("<html><body></body></html>",
            "let t=new EventTarget(); let seen=[]; t.addEventListener('go', e=>seen.push('go')); \
             let ev={type:'go'}; t.dispatchEvent(ev); t.removeEventListener('go'); t.dispatchEvent(ev); \
             let c=new AbortController(); c.signal.addEventListener('abort', ()=>seen.push('abort')); c.abort(); \
             console.log(c.signal.aborted); queueMicrotask(()=>seen.push('micro'));");
        assert_eq!(it.logs.join("|"), "log: true");
        assert_eq!(it.animations_seen_for_test(), "go,abort,micro");
    }

    #[test]
    fn proxy_reflect_and_object_static() {
        let out = run("let target={a:1}; let p=new Proxy(target,{get(t,k){return t[k]*2}, set(t,k,v){t[k]=v+1; return true;}}); \
            console.log(p.a); p.b=4; console.log(target.b, Reflect.has(target,'a'), Reflect.get(target,'a')); \
            console.log(Reflect.ownKeys(target).join(',')); \
            let frozen=Object.freeze({x:1}); frozen.x=2; console.log(frozen.x); \
            let proto={hello(){return 'hi'}}; let child=Object.create(proto); console.log(child.hello()); \
            let defined=Object.defineProperty({}, 'k', {value:7}); console.log(defined.k);");
        assert_eq!(out, "log: 2\nlog: 5 true 1\nlog: a,b\nlog: 1\nlog: hi\nlog: 7");
    }

    #[test]
    fn strings_and_conditionals() {
        assert_eq!(run("let s='Hello'.toLowerCase(); console.log(s.includes('ell') ? 'yes':'no');"), "log: yes");
    }
}



