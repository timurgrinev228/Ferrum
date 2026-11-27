//! JS conformance tests against the ferrum-js interpreter.
//!
//! Every snippet is executed through the same pipeline the browser uses:
//! lexer -> parser -> tree-walking interpreter, with console.log as the probe.

use ferrum_js::Interp;

fn run(code: &str) -> String {
    let mut it = Interp::new(
        ferrum_html::parse("<html><body></body></html>"),
        Vec::new(),
        "http://localhost/".into(),
    );
    it.run_scripts(&[(code.into(), String::new())]).unwrap();
    it.logs.join("\n")
}

#[test]
fn map_and_set() {
    let out = run(
        "let m = new Map([['x', 1], ['y', 2]]); \
         m.set('x', 9).set('z', 3); \
         console.log(m.size, m.get('x'), m.has('y')); \
         console.log(m.delete('y'), m.has('y'), m.size); \
         let order = []; m.forEach((v, k) => order.push(k + ':' + v)); \
         console.log(order.join(',')); \
         let it = m[Symbol.iterator](); \
         console.log(it.next().value.join('='), it.next().value.join('=')); \
         let s = new Set([1, 2, 2, 3]); s.add(4).delete(1); \
         console.log(s.size, s.has(2), [...s].join(',')); \
         m.clear(); console.log(m.size);",
    );
    assert_eq!(
        out,
        "log: 3 9 true\nlog: true false 2\nlog: x:9,z:3\nlog: x=9 z=3\nlog: 3 true 2,3,4\nlog: 0"
    );
}

#[test]
fn array_methods() {
    let out = run(
        "let a = [1, 2, 3]; a.push(4); \
         console.log(a.join('-'), a.pop(), a.length, a.at(-1)); \
         console.log(a.slice(1, 3).join(','), a.slice().join(',')); \
         console.log(a.indexOf(2), a.includes(7), Array.isArray(a)); \
         console.log(a.map((x, i) => i + ':' + x).join(',')); \
         console.log(a.filter(x => x % 2 === 0).join(',')); \
         console.log(a.reduce((acc, x) => acc + x, 10)); \
         console.log(a.reduce((acc, x) => acc + x)); \
         console.log(a.some(x => x > 2), a.every(x => x > 0), a.find(x => x > 2)); \
         console.log([1, [2, [3]]].flat(2).join(','), [1, 2].keys().join(','));",
    );
    assert_eq!(
        out,
        "log: 1-2-3-4 4 3 3\nlog: 2,3 1,2,3\nlog: 1 false true\nlog: 0:1,1:2,2:3\nlog: 2\nlog: 16\nlog: 6\nlog: true true 3\nlog: 1,2,3 0,1"
    );
}

#[test]
fn string_methods() {
    let out = run(
        "const s = '  Hello,World  '; \
         console.log(s.length, s.trim(), s.trim().toUpperCase(), s.trim().toLowerCase()); \
         console.log(s.indexOf('World'), s.includes('Hello'), s.startsWith('  He'), s.endsWith('  ')); \
         console.log('abcdef'.charAt(2), 'abcdef'.slice(1, 4), 'abcdef'.substring(0, 3)); \
         console.log('abc'.at(-1), 'ab'.padStart(4, '0'), 'ab'.padEnd(4, '-')); \
         console.log('ab'.repeat(3), 'a-b-c'.split('-').join('|')); \
         console.log('one two'.replace(' ', '+'));",
    );
    assert_eq!(
        out,
        "log: 15 Hello,World HELLO,WORLD hello,world\nlog: 8 true true true\nlog: c bcd abc\nlog: c 00ab ab--\nlog: ababab a|b|c\nlog: one+two"
    );
}

#[test]
fn destructuring() {
    let out = run(
        "const o = { a: 1, b: { c: 2 }, d: 9, e: 10 }; \
         const { a, b: nested, d: renamed = 5, ...rest } = o; \
         const arr = [10, 20, 30, 40]; \
         const [first, , third = 99, ...tail] = arr; \
         const [missing = 7] = []; \
         console.log(a, nested.c, renamed, JSON.stringify(rest)); \
         console.log(first, third, tail.join(','), missing);",
    );
    assert_eq!(out, "log: 1 2 9 {\"e\":10}\nlog: 10 30 40 7");
}

#[test]
fn spread_and_rest_parameters() {
    let out = run(
        "const a = [1, 2]; const b = [0, ...a, 3]; \
         function joinAll(sep, ...parts) { return parts.join(sep); } \
         const o = { ...{ x: 1, y: 2 }, z: 3 }; \
         const overridden = { ...{ x: 1 }, x: 9 }; \
         console.log(b.join(','), joinAll('-', ...a, 4)); \
         console.log(o.x + o.y + o.z, overridden.x, Math.max(...a));",
    );
    assert_eq!(out, "log: 0,1,2,3 1-2-4\nlog: 6 9 2");
}

#[test]
fn optional_chaining_and_nullish() {
    let out = run(
        "const o = { a: { b: 2 }, f() { return 3; } }; \
         const nil = null; \
         console.log(o?.a?.b, nil?.a?.b, o?.['a']?.b, nil?.f?.()); \
         console.log(o?.f?.(), undefined ?? 'fallback', null ?? 'other'); \
         console.log((null ?? 7) + 1, (undefined ?? 'x') + '!'); \
         let x = null; x ??= 5; let y = 0; y ||= 7; let z = 1; z &&= 9; \
         console.log(x, y, z);",
    );
    assert_eq!(
        out,
        "log: 2 undefined 2 undefined\nlog: 3 fallback other\nlog: 8 x!\nlog: 5 7 9"
    );
}

#[test]
fn classes_extends_and_super() {
    let out = run(
        "class Base { constructor(x) { this.x = x; } value() { return this.x; } static tag() { return 'Base'; } } \
         class Child extends Base { value() { return super.value() * 2; } static tag() { return 'Child'; } } \
         const c = new Child(4); \
         console.log(c.x, c.value(), Child.tag(), Base.tag()); \
         console.log(typeof c, typeof Base);",
    );
    assert_eq!(out, "log: 4 8 Child Base\nlog: object object");
}

#[test]
fn template_literals() {
    let out = run(
        "const name = 'world'; \
         console.log(`hello ${name}`); \
         console.log(`${1 + 2} ${'a' + 'b'} ${name.toUpperCase()}`); \
         console.log(`x${1}y${2}z`); \
         console.log(`plain`);",
    );
    assert_eq!(
        out,
        "log: hello world\nlog: 3 ab WORLD\nlog: x1y2z\nlog: plain"
    );
}

#[test]
fn promise_then_chains() {
    let out = run(
        "Promise.resolve(2).then(x => x * 3).then(x => console.log('value:' + x)); \
         Promise.all([1, 2, 3]).then(a => console.log(a.join('-'))); \
         Promise.resolve(5).then(function (x) { return x + 1; }).then(x => console.log(x));",
    );
    assert_eq!(out, "log: value:6\nlog: 1-2-3\nlog: 6");
}
