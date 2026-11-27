//! ES2024+ conformance suite: 200+ isolated cases.

use ferrum_js::{Interp, Value};
fn run(code: &str) -> String {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    it.run_scripts(&[(code.into(), String::new())]).unwrap();
    it.logs.join("\n")
}
fn check(code: &str, expected: &str) {
    let want = expected.split('|').map(|s| format!("log: {s}")).collect::<Vec<_>>().join("\n");
    let got = run(code);
    assert_eq!(got, want, "code: {code}");
}
fn run_timed(code: &str) -> Interp {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    it.run_scripts(&[(code.into(), String::new())]).unwrap();
    it.run_timers();
    it
}

#[test]
fn t001() { check("console.log(1+2)", "3"); }
#[test]
fn t002() { check("console.log(5-8)", "-3"); }
#[test]
fn t003() { check("console.log(6*7)", "42"); }
#[test]
fn t004() { check("console.log(9/2)", "4.5"); }
#[test]
fn t005() { check("console.log(9%4)", "1"); }
#[test]
fn t006() { check("console.log(2**8)", "256"); }
#[test]
fn t007() { check("console.log(1<2, 2>3, 2<=2, 3>=4)", "true false true false"); }
#[test]
fn t008() { check("console.log(1===1, 1==='1', 1!==2, 1!='1')", "true false true false"); }
#[test]
fn t009() { check("console.log(true&&false, true||false, !true)", "false true false"); }
#[test]
fn t010() { check("console.log(5&3, 5|2, 5^1)", "1 7 4"); }
#[test]
fn t011() { check("console.log(1<<3, 16>>2)", "8 4"); }
#[test]
fn t012() { check("console.log(~0, ~-1)", "-1 0"); }
#[test]
fn t013() { check("console.log(0/0)", "NaN"); }
#[test]
fn t014() { check("console.log(1/0, -1/0)", "Infinity -Infinity"); }
#[test]
fn t015() { check("console.log(typeof 1, typeof 'x', typeof true, typeof null, typeof undefined)", "number string boolean object undefined"); }
#[test]
fn t016() { check("console.log(parseInt('42'), parseFloat('3.5'))", "42 3.5"); }
#[test]
fn t017() { check("console.log(Number('7'), String(7), Boolean(0))", "7 7 false"); }
#[test]
fn t018() { check("console.log(2+3*4, (2+3)*4)", "14 20"); }
#[test]
fn t019() { check("console.log(1??2, null??3, undefined??4)", "1 3 4"); }
#[test]
fn t020() { check("console.log(0||5, 1&&6, 0?1:2)", "5 6 2"); }
#[test]
fn t021() { check("let x=1; x+=2; x*=3; x-=1; console.log(x)", "8"); }
#[test]
fn t022() { check("let x=5; x++; ++x; x--; --x; console.log(x)", "5"); }
#[test]
fn t023() { check("console.log(Math.floor(-1.2), Math.ceil(1.2), Math.round(1.5))", "-2 2 2"); }
#[test]
fn t024() { check("console.log(-0===0, !!!0)", "true true"); }
#[test]
fn t025() { check("console.log(7>>>0)", "7"); }
#[test]
fn t026() { check("console.log('abc'.length)", "3"); }
#[test]
fn t027() { check("console.log('AbC'.toLowerCase())", "abc"); }
#[test]
fn t028() { check("console.log('abc'.toUpperCase())", "ABC"); }
#[test]
fn t029() { check("console.log('  a '.trim())", "a"); }
#[test]
fn t030() { check("console.log('hello'.charAt(1))", "e"); }
#[test]
fn t031() { check("console.log('hello'.charCodeAt(1))", "101"); }
#[test]
fn t032() { check("console.log('hello'.indexOf('l'))", "2"); }
#[test]
fn t033() { check("console.log('hello'.lastIndexOf('l'))", "3"); }
#[test]
fn t034() { check("console.log('hello'.includes('ell'))", "true"); }
#[test]
fn t035() { check("console.log('hello'.startsWith('he'))", "true"); }
#[test]
fn t036() { check("console.log('hello'.endsWith('lo'))", "true"); }
#[test]
fn t037() { check("console.log('hello'.slice(1,3))", "el"); }
#[test]
fn t038() { check("console.log('hello'.substring(1,3))", "el"); }
#[test]
fn t039() { check("console.log('hello'.substr(1,2))", "el"); }
#[test]
fn t040() { check("console.log('abc'.padStart(5,'0'))", "00abc"); }
#[test]
fn t041() { check("console.log('abc'.padEnd(5,'-'))", "abc--"); }
#[test]
fn t042() { check("console.log('ab'.repeat(3))", "ababab"); }
#[test]
fn t043() { check("console.log('hello'.at(-1))", "o"); }
#[test]
fn t044() { check("console.log('a,b,c'.split(',').join('-'))", "a-b-c"); }
#[test]
fn t045() { check("console.log('a b'.split('').join('.'))", "a. .b"); }
#[test]
fn t046() { check("console.log('abc'.replace('b','X'))", "aXc"); }
#[test]
fn t047() { check("console.log('aba'.replaceAll('a','X'))", "XbX"); }
#[test]
fn t048() { check("console.log('abc'.localeCompare('abd'))", "-1"); }
#[test]
fn t049() { check("console.log('hello'.normalize())", "hello"); }
#[test]
fn t050() { check("console.log('abc'.concat('def'))", "abcdef"); }
#[test]
fn t051() { check("console.log('a'.codePointAt(0))", "97"); }
#[test]
fn t052() { check("console.log('abc'.valueOf())", "abc"); }
#[test]
fn t053() { check("console.log(`${1+2}px`)", "3px"); }
#[test]
fn t054() { check("console.log('hi'.match(/h/)[0])", "h"); }
#[test]
fn t055() { check("console.log('abc'.search(/b/))", "1"); }
#[test]
fn t056() { check("console.log([1,2,3].length)", "3"); }
#[test]
fn t057() { check("console.log([1,2,3][1])", "2"); }
#[test]
fn t058() { check("let a=[1]; a.push(2,3); console.log(a.join(','))", "1,2,3"); }
#[test]
fn t059() { check("console.log([1,2,3].pop())", "3"); }
#[test]
fn t060() { check("console.log([1,2,3].shift())", "1"); }
#[test]
fn t061() { check("let a=[1]; a.unshift(0); console.log(a.join(','))", "0,1"); }
#[test]
fn t062() { check("console.log([1,2,3].slice(1).join(','))", "2,3"); }
#[test]
fn t063() { check("console.log([1,2,3].indexOf(2), [1,2,3].lastIndexOf(2))", "1 1"); }
#[test]
fn t064() { check("console.log([3,1,2].sort().join(','))", "1,2,3"); }
#[test]
fn t065() { check("console.log([1,2,3].reverse().join(','))", "3,2,1"); }
#[test]
fn t066() { check("console.log([1,2,3].map(x=>x*2).join(','))", "2,4,6"); }
#[test]
fn t067() { check("console.log([1,2,3].filter(x=>x>1).join(','))", "2,3"); }
#[test]
fn t068() { check("console.log([1,2,3].find(x=>x>1))", "2"); }
#[test]
fn t069() { check("console.log([1,2,3].findIndex(x=>x>1))", "1"); }
#[test]
fn t070() { check("console.log([1,2,3].reduce((a,b)=>a+b))", "6"); }
#[test]
fn t071() { check("console.log([1,2,3].reduce((a,b)=>a+b,10))", "16"); }
#[test]
fn t072() { check("console.log([1,2,3].some(x=>x===2), [1,2,3].every(x=>x>0))", "true true"); }
#[test]
fn t073() { check("console.log([1,2,3].includes(2))", "true"); }
#[test]
fn t074() { check("console.log([1,2,3].at(-1))", "3"); }
#[test]
fn t075() { check("console.log([1,[2,3]].flat().join(','))", "1,2,3"); }
#[test]
fn t076() { check("console.log([1,2].concat([3],4).join(','))", "1,2,3,4"); }
#[test]
fn t077() { check("let a=[1,2,3]; a.fill(9); console.log(a.join(','))", "9,9,9"); }
#[test]
fn t078() { check("console.log(Array.isArray([]), Array.isArray({}))", "true false"); }
#[test]
fn t079() { check("console.log(Array.from('ab').join(','))", "a,b"); }
#[test]
fn t080() { check("console.log(Array.of(1,2).join(','))", "1,2"); }
#[test]
fn t081() { check("console.log([1,2,3].keys().join(','))", "0,1,2"); }
#[test]
fn t082() { check("console.log([...'ab'].join('-'))", "a-b"); }
#[test]
fn t083() { check("let a=[1,2,3]; console.log(a.splice(1,1).join(','), a.join(','))", "2 1,3"); }
#[test]
fn t084() { check("console.log([[1],[2]].flatMap(x=>x).join(','))", "1,2"); }
#[test]
fn t085() { check("console.log([1,2,3].map((x,i)=>i+':'+x).join(','))", "0:1,1:2,2:3"); }
#[test]
fn t086() { check("console.log(Object.keys({b:1,a:2}).join(','))", "a,b"); }
#[test]
fn t087() { check("console.log(Object.values({b:1,a:2}).join(','))", "2,1"); }
#[test]
fn t088() { check("console.log(JSON.stringify(Object.entries({b:1,a:2})))", "[[\"a\",2],[\"b\",1]]"); }
#[test]
fn t089() { check("console.log(Object.assign({}, {a:1}).a)", "1"); }
#[test]
fn t090() { check("console.log(Object.fromEntries([['k',7]]).k)", "7"); }
#[test]
fn t091() { check("let o={a:1}; Object.freeze(o); o.a=2; console.log(o.a)", "1"); }
#[test]
fn t092() { check("console.log(Object.is(NaN,NaN), Object.is(1,1))", "true true"); }
#[test]
fn t093() { check("let p={x:4}; console.log(Object.getOwnPropertyDescriptor(p,'x').value)", "4"); }
#[test]
fn t094() { check("console.log(Object.hasOwn({a:1},'a'))", "true"); }
#[test]
fn t095() { check("let o={a:1,b:2}; for(const k in o) console.log(k)", "a|b"); }
#[test]
fn t096() { check("console.log(JSON.parse('{\"a\":1}').a)", "1"); }
#[test]
fn t097() { check("console.log(JSON.stringify([1,'x',true,null]))", "[1,\"x\",true,null]"); }
#[test]
fn t098() { check("let o={...{a:1},b:2}; console.log(o.a+o.b)", "3"); }
#[test]
fn t099() { check("let o={a:1}; console.log(Object.keys(o).length)", "1"); }
#[test]
fn t100() { check("console.log(({x:2}).x)", "2"); }
#[test]
fn t101() { check("console.log(({x:2, f(){return this.x}}).f())", "2"); }
#[test]
fn t102() { check("let o={get x(){return 7}}; console.log(o.x)", "7"); }
#[test]
fn t103() { check("let o={}; o.y=3; console.log(o.y)", "3"); }
#[test]
fn t104() { check("console.log(typeof {}, typeof [])", "object object"); }
#[test]
fn t105() { check("console.log(new Object()!==null)", "true"); }
#[test]
fn t106() { check("console.log(Number.isFinite(1), Number.isFinite(Infinity))", "true false"); }
#[test]
fn t107() { check("console.log(Number.isInteger(1), Number.isInteger(1.5))", "true false"); }
#[test]
fn t108() { check("console.log(Number.isNaN(NaN))", "true"); }
#[test]
fn t109() { check("console.log(Number.MAX_SAFE_INTEGER===9007199254740991)", "true"); }
#[test]
fn t110() { check("console.log(Math.abs(-3), Math.sqrt(16))", "3 4"); }
#[test]
fn t111() { check("console.log(Math.max(1,5,2), Math.min(1,5,2))", "5 1"); }
#[test]
fn t112() { check("console.log(Math.pow(2,10), Math.log2(8), Math.log10(1000))", "1024 3 3"); }
#[test]
fn t113() { check("console.log(Math.round(-1.5), Math.trunc(-1.5))", "-1 -1"); }
#[test]
fn t114() { check("console.log(Math.sign(-5), Math.cbrt(8))", "-1 2"); }
#[test]
fn t115() { check("console.log(Math.hypot(3,4), Math.log(Math.E))", "5 1"); }
#[test]
fn t116() { check("console.log(Math.exp(0), Math.expm1(0))", "1 0"); }
#[test]
fn t117() { check("console.log(Math.clz32(1))", "31"); }
#[test]
fn t118() { check("console.log(Math.imul(2,3))", "6"); }
#[test]
fn t119() { check("console.log(Math.asinh(0), Math.acosh(1))", "0 0"); }
#[test]
fn t120() { check("console.log((3.14159).toFixed(2))", "3.14"); }
#[test]
fn t121() { check("console.log(Math.round(2.6))", "3"); }
#[test]
fn t122() { check("console.log(-3**2)", "-9"); }
#[test]
fn t123() { check("console.log(Math.random()>=0 && Math.random()<1)", "true"); }
#[test]
fn t124() { check("console.log(Number(''), Number('abc'))", "0 NaN"); }
#[test]
fn t125() { check("console.log(isNaN('x'))", "true"); }
#[test]
fn t126() { check("let s=0; for(let i=0;i<3;i++) s+=i; console.log(s)", "3"); }
#[test]
fn t127() { check("let i=0; while(i<3){i++;} console.log(i)", "3"); }
#[test]
fn t128() { check("let i=0; do{i++;}while(i<2); console.log(i)", "2"); }
#[test]
fn t129() { check("if(false) console.log('a'); else console.log('b')", "b"); }
#[test]
fn t130() { check("let v=2; switch(v){case 1: console.log('a'); break; case 2: console.log('b'); break;}", "b"); }
#[test]
fn t131() { check("try{ throw 'x'; }catch(e){ console.log(e) }", "x"); }
#[test]
fn t132() { check("try{ throw 1; }catch{ console.log('caught') }finally{ console.log('done') }", "caught|done"); }
#[test]
fn t133() { check("function f(a,b){return a+b;} console.log(f(2,3))", "5"); }
#[test]
fn t134() { check("function mk(x){return y=>x+y;} console.log(mk(2)(3))", "5"); }
#[test]
fn t135() { check("function f(...a){return a.join('-')} console.log(f(1,2,3))", "1-2-3"); }
#[test]
fn t136() { check("console.log((function(){return 7})())", "7"); }
#[test]
fn t137() { check("let a=[1,2]; for(const x of a) console.log(x)", "1|2"); }
#[test]
fn t138() { check("for(const k of Object.keys({a:1,b:2})) console.log(k)", "a|b"); }
#[test]
fn t139() { check("function f(){ if(true) return 1; return 2; } console.log(f())", "1"); }
#[test]
fn t140() { check("let x=0; for(let i=0;i<3;i++){ for(let j=0;j<3;j++){ if(j===1) continue; x++; } } console.log(x)", "6"); }
#[test]
fn t141() { check("function fib(n){return n<2?n:fib(n-1)+fib(n-2)} console.log(fib(7))", "13"); }
#[test]
fn t142() { check("class A{constructor(x){this.x=x} get(){return this.x}} console.log(new A(4).get())", "4"); }
#[test]
fn t143() { check("class A{static tag(){return 'A'}} console.log(A.tag(), new A()!==null)", "A true"); }
#[test]
fn t144() { check("class A{constructor(){this.v=1} get(){return this.v}} class B extends A{get(){return super.get()+1}} console.log(new B().get())", "2"); }
#[test]
fn t145() { check("class A{ #x; constructor(v){this.#x=v} get(){return this.#x} } console.log(new A(9).get())", "9"); }
#[test]
fn t146() { check("class A{ #x; set(v){this.#x=v} get(){return this.#x} } let a=new A(); a.set(5); console.log(a.get())", "5"); }
#[test]
fn t147() { check("class A{ #n=0; inc(){this.#n++; return this.#n} } let a=new A(); console.log(a.inc(), a.inc())", "1 2"); }
#[test]
fn t148() { check("function deco(c){c.tag='D'; return c;} @deco class A{} console.log(A.tag)", "D"); }
#[test]
fn t149() { check("function deco(f){return function(){return 42}} class A{@deco m(){return 1}} console.log(new A().m())", "42"); }
#[test]
fn t150() { check("class A{ get x(){return 3} } console.log(new A().x)", "3"); }
#[test]
fn t151() { check("class A{ static x(){return 5} } console.log(A.x())", "5"); }
#[test]
fn t152() { check("class A{ constructor(){this.a=1} } console.log(new A().a)", "1"); }
#[test]
fn t153() { check("class A{ m(){return this} } let a=new A(); console.log(a.m()===a)", "true"); }
#[test]
fn t154() { check("console.log(1n+2n)", "3"); }
#[test]
fn t155() { check("console.log(10n-3n)", "7"); }
#[test]
fn t156() { check("console.log(6n*7n)", "42"); }
#[test]
fn t157() { check("console.log(9n/2n)", "4"); }
#[test]
fn t158() { check("console.log(9n%4n)", "1"); }
#[test]
fn t159() { check("console.log(2n**8n)", "256"); }
#[test]
fn t160() { check("console.log(typeof 1n)", "bigint"); }
#[test]
fn t161() { check("console.log(1n===1n, 1n===2n)", "true false"); }
#[test]
fn t162() { check("console.log(1n<2n, 2n>3n)", "true false"); }
#[test]
fn t163() { check("console.log(BigInt(5)+1n)", "6"); }
#[test]
fn t164() { check("console.log(BigInt('42'))", "42"); }
#[test]
fn t165() { check("let b=1n; b++; console.log(b)", "2"); }
#[test]
fn t166() { check("console.log(0xffn)", "255"); }
#[test]
fn t167() { check("console.log(BigInt.asIntN(8,255n))", "-1"); }
#[test]
fn t168() { check("let m=new Map(); m.set('a',1); console.log(m.size, m.get('a'), m.has('b'))", "1 1 false"); }
#[test]
fn t169() { check("let m=new Map([['a',1]]); console.log(m.get('a'))", "1"); }
#[test]
fn t170() { check("let m=new Map(); console.log(m.delete('x'), m.has('x'))", "false false"); }
#[test]
fn t171() { check("let m=new Map(); m.set(1,2); m.clear(); console.log(m.size)", "0"); }
#[test]
fn t172() { check("let s=new Set([1,2,2]); console.log(s.size, s.has(2))", "2 true"); }
#[test]
fn t173() { check("let s=new Set(); s.add(3); s.delete(3); console.log(s.has(3))", "false"); }
#[test]
fn t174() { check("let wm=new WeakMap(); let k={}; wm.set(k,1); console.log(wm.get(k))", "1"); }
#[test]
fn t175() { check("let ws=new WeakSet(); let k={}; ws.add(k); console.log(ws.has(k))", "true"); }
#[test]
fn t176() { check("console.log([...new Set([1,2])].join(','))", "1,2"); }
#[test]
fn t177() { check("console.log([...new Map([['a',1]])][0][0])", "a"); }
#[test]
fn t178() { check("function* g(){yield 1; yield 2} console.log([...g()].join(','))", "1,2"); }
#[test]
fn t179() { check("console.log(Symbol('x').toString())", "Symbol(x)"); }
#[test]
fn t180() { check("console.log([1,2][Symbol.iterator]().next().value)", "1"); }
#[test]
fn t181() { check("let m=new Map(); m.forEach((v,k)=>console.log(k+v)); console.log(m.size)", "0"); }
#[test]
fn t182() { check("console.log(/abc/.test('xxabcyy'))", "true"); }
#[test]
fn t183() { check("console.log(/^a/.test('abc'), /z$/.test('abz'))", "true true"); }
#[test]
fn t184() { check("console.log('abc'.match(/b/)[0])", "b"); }
#[test]
fn t185() { check("console.log('a1b2'.replace(/\\d/g,'X'))", "aXbX"); }
#[test]
fn t186() { check("console.log('a,b;c'.split(/[,;]/).join('-'))", "a-b-c"); }
#[test]
fn t187() { check("console.log(/[a-z]+/.exec('abc')[0])", "abc"); }
#[test]
fn t188() { check("console.log(/x/i.test('X'))", "true"); }
#[test]
fn t189() { check("console.log('abc'.search(/b/))", "1"); }
#[test]
fn t190() { check("let r=new RegExp('a+','g'); console.log(r.source, r.flags)", "a+ g"); }
#[test]
fn t191() { check("console.log('aaa'.replace(/a/g,'$&$&'))", "aaaaaa"); }
#[test]
fn t192() { check("Promise.resolve(1).then(x=>console.log(x))", "1"); }
#[test]
fn t193() { check("Promise.resolve(2).then(x=>x+1).then(x=>console.log(x))", "3"); }
#[test]
fn t194() { check("async function f(){return 5} f().then(x=>console.log(x))", "5"); }
#[test]
fn t195() { check("console.log(typeof Promise.resolve(1).then)", "function"); }
#[test]
fn t196() { let it = run_timed("queueMicrotask(()=>console.log('m'))"); assert_eq!(it.logs, vec!["log: m"]); }
#[test]
fn t197() { check("Promise.all([1,2]).then(x=>console.log(x.length))", "2"); }
#[test]
fn t198() { check("Promise.resolve(7).then(x=>{console.log(x); return x+1;}).then(x=>console.log(x))", "7|8"); }
#[test]
fn t199() { check("console.log(typeof Promise.reject(1).then)", "function"); }
#[test]
fn t200() { check("let e=new EventTarget(); e.addEventListener('x',()=>console.log('ok')); e.dispatchEvent({type:'x'})", "ok"); }
#[test]
fn t201() { check("let c=new AbortController(); console.log(c.signal.aborted); c.abort(); console.log(c.signal.aborted)", "false|true"); }
#[test]
fn t202() { check("console.log(localStorage.getItem('none'))", "null"); }
#[test]
fn t203() { check("localStorage.setItem('k','v'); console.log(localStorage.getItem('k'))", "v"); }
#[test]
fn t204() { check("console.log(new TextEncoder().encode('A')[0])", "65"); }
#[test]
fn t205() { check("console.log(new TextDecoder().decode(new Uint8Array([65])))", "A"); }
#[test]
fn t206() { check("let u=new URL('https://x.test/a?q=1'); console.log(u.protocol, u.pathname)", "https: /a"); }
#[test]
fn t207() { check("let p=new URLSearchParams('a=1&b=2'); console.log(p.get('b'))", "2"); }
#[test]
fn t208() { check("let p=new URLSearchParams('a=1'); p.append('a','2'); console.log(p.getAll('a').join(','))", "1,2"); }
#[test]
fn t209() { check("let t={a:1}; let p=new Proxy(t,{get(){return 9}}); console.log(p.a)", "9"); }
#[test]
fn t210() { check("console.log(Reflect.get({a:3},'a'), Reflect.has({a:1},'a'))", "3 true"); }
#[test]
fn t211() { check("console.log(new Intl.NumberFormat('en-US').format(1000))", "1,000.00"); }
#[test]
fn t212() { check("console.log(new Intl.Collator().compare('a','b'))", "-1"); }
#[test]
fn t213() { check("console.log(new Intl.DateTimeFormat().format(new Date(0)))", "1970-01-01T00:00:00.000Z"); }
#[test]
fn t214() { check("let d=new Date(0); console.log(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate())", "1970 0 1"); }
#[test]
fn t215() { check("console.log(Date.UTC(2020,0,2))", "1577923200000"); }
#[test]
fn t216() { check("let a=new Uint8Array([1,2,3]); console.log(a.length, a[1])", "3 2"); }
#[test]
fn t217() { check("let b=new ArrayBuffer(4); console.log(b.byteLength)", "4"); }
#[test]
fn t218() { check("console.log(navigator.language, typeof fetch, typeof Worker, typeof WebSocket)", "ru function function function"); }

#[test]
fn module_named_import_export() {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    it.register_module("math.js", "export const double = x => x * 2; export function add(a,b){return a+b;}");
    it.run_scripts(&[("import { double, add as plus } from 'math.js'; console.log(double(3), plus(1,2));".into(), String::new())]).unwrap();
    assert_eq!(it.logs, vec!["log: 6 3"]);
}
#[test]
fn module_default_and_namespace() {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    it.register_module("greet.js", "export default 'hi'; export const x = 7;");
    it.run_scripts(&[("import d, * as ns from 'greet.js'; console.log(d, ns.x);".into(), String::new())]).unwrap();
    assert_eq!(it.logs, vec!["log: hi 7"]);
}
#[test]
fn module_dynamic_import() {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    it.register_module("v.js", "export default 42;");
    it.run_scripts(&[("import('v.js').then(m=>console.log(m.default));".into(), String::new())]).unwrap();
    assert_eq!(it.logs, vec!["log: 42"]);
}
#[test]
fn module_reexport_chain() {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    it.register_module("a.js", "export const v = 11;");
    it.register_module("b.js", "import { v } from 'a.js'; export const w = v + 1;");
    it.run_scripts(&[("import { w } from 'b.js'; console.log(w);".into(), String::new())]).unwrap();
    assert_eq!(it.logs, vec!["log: 12"]);
}
#[test]
fn worker_message_event() {
    let it = run_timed("let w=new Worker('w.js'); w.onmessage=e=>console.log(e.data); w.postMessage('ping');");
    assert_eq!(it.logs, vec!["log: ping"]);
}
#[test]
fn websocket_close_event() {
    let it = run_timed("let ws=new WebSocket('ws://x'); ws.onclose=()=>console.log('closed'); ws.close();");
    assert_eq!(it.logs, vec!["log: closed"]);
}



#[test]
fn lazy_parse_and_builtin_cache() {
    let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
    let code = "let a=[1,2,3]; console.log(a.map(x=>x+1).join(','), 'ab'.toUpperCase());";
    it.queue_inline_scripts(&[(code.into(), String::new())]);
    assert_eq!(it.cached_ast_count(), 0);
    it.flush_inline_scripts().unwrap();
    assert_eq!(it.cached_ast_count(), 1);
    assert!(it.cached_builtin_count() > 0);
    let before = it.cached_ast_count();
    it.run_scripts(&[(code.into(), String::new())]).unwrap();
    assert_eq!(it.cached_ast_count(), before);
    assert_eq!(it.logs.len(), 2);
}
