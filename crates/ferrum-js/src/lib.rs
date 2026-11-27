//! Small JavaScript engine written from scratch: lexer → Pratt parser → tree-walking interpreter.
//!
//! Supports variables, closures, objects, arrays, control flow, exceptions,
//! DOM bindings, events and a useful subset of the standard library.

pub mod ast;
pub mod interp;
pub mod lexer;
pub mod parser;

pub use ast::{Expr, Stmt};
pub use interp::{Interp, Value, to_num, to_string, truthy};
pub use parser::parse;

#[cfg(test)]
mod tests {
    use super::*;
    fn run(code: &str) -> String {
        let mut it = Interp::new(ferrum_html::parse("<html><body></body></html>"), Vec::new(), "http://localhost/".into());
        it.run_scripts(&[(code.into(), String::new())]).unwrap();
        it.logs.join("\n")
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
        assert_eq!(run("let re=/[a-z]+/gi; console.log(typeof re, 9/3);"), "log: string 3");
    }
    #[test]
    fn object_methods() {
        assert_eq!(run("let o={x:2, double(){return this.x*2}}; console.log(o.double());"), "log: 4");
    }
    #[test]
    fn strings_and_conditionals() {
        assert_eq!(run("let s='Hello'.toLowerCase(); console.log(s.includes('ell') ? 'yes':'no');"), "log: yes");
    }
}
