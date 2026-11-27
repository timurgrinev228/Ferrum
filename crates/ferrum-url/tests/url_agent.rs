use ferrum_url::{ParseError, Url, domain_to_ascii, domain_to_unicode, percent_decode, percent_encode, punycode_decode, punycode_encode};

#[test]
fn absolute_http_roundtrip() {
    let u = Url::parse("HTTP://User:P%40ss@Example.COM.:080/a/./b/../c?q=a%20b#f").unwrap();
    assert_eq!(u.scheme, "http");
    assert_eq!(u.username, "User");
    assert_eq!(u.password.as_deref(), Some("P@ss"));
    assert_eq!(u.host_str(), "example.com");
    assert_eq!(u.port, Some(80));
    assert_eq!(u.path, "/a/c");
    assert_eq!(u.query.as_deref(), Some("q=a%20b"));
    assert_eq!(u.fragment.as_deref(), Some("f"));
    assert_eq!(u.to_string(), "http://User:P%40ss@example.com/a/c?q=a%20b#f");
}

#[test]
fn default_ports_and_origin() {
    let u = Url::parse("https://EXAMPLE.com:443/x").unwrap();
    assert_eq!(u.origin(), "https://example.com");
    assert_eq!(u.to_string(), "https://example.com/x");

    let u = Url::parse("http://example.com:80").unwrap();
    assert_eq!(u.origin(), "http://example.com");
    assert_eq!(u.to_string(), "http://example.com/");

    assert_eq!(Url::parse("ws://Example.COM:80/x").unwrap().origin(), "ws://example.com");
    assert_eq!(
        Url::parse("wss://Example.COM:443/x").unwrap().origin(),
        "wss://example.com"
    );
    assert_eq!(
        Url::parse("http://example.com:8080/x").unwrap().origin(),
        "http://example.com:8080"
    );
}

#[test]
fn opaque_origins() {
    for raw in [
        "data:text/plain,hello",
        "about:blank",
        "file:///tmp/x",
        "mailto:user@example.com",
        "custom:opaque",
    ] {
        let u = Url::parse(raw).unwrap();
        assert_eq!(u.origin(), "null", "{raw}");
    }
    assert!(Url::parse("data:text/plain,x").unwrap().cannot_be_a_base);
    assert!(Url::parse("data:text/plain,x").unwrap().join("y").is_err());
    assert_eq!(
        Url::parse("data:text/plain,hi%20there").unwrap().to_string(),
        "data:text/plain,hi%20there"
    );
    assert_eq!(Url::parse("about:blank").unwrap().to_string(), "about:blank");
}

#[test]
fn idna_punycode() {
    assert_eq!(punycode_encode("bücher"), "bcher-kva");
    assert_eq!(punycode_decode("bcher-kva").as_deref(), Some("bücher"));
    assert_eq!(domain_to_ascii("bücher.example").unwrap(), "xn--bcher-kva.example");
    assert_eq!(domain_to_unicode("xn--bcher-kva.example").unwrap(), "bücher.example");
    assert_eq!(domain_to_ascii("пример.рф").unwrap(), "xn--e1afmkfd.xn--p1ai");

    let u = Url::parse("https://пример.рф/путь").unwrap();
    assert_eq!(u.host_str(), "xn--e1afmkfd.xn--p1ai");
    assert_eq!(u.path, "/%D0%BF%D1%83%D1%82%D1%8C");
    assert_eq!(
        u.to_string(),
        "https://xn--e1afmkfd.xn--p1ai/%D0%BF%D1%83%D1%82%D1%8C"
    );

    let u = Url::parse("http://BÜCHER.example/").unwrap();
    assert_eq!(u.host_str(), "xn--bcher-kva.example");
    let u = Url::parse("http://xn--bcher-kva.example/").unwrap();
    assert_eq!(u.host_str(), "xn--bcher-kva.example");
}

#[test]
fn percent_encoding() {
    assert_eq!(percent_encode("a b&c"), "a%20b%26c");
    assert_eq!(percent_decode("%41%2f%zz%C3"), b"A/%zz\xC3");

    let u = Url::parse("http://example.com/a b?x=\"y\"#f<g>").unwrap();
    assert_eq!(u.path, "/a%20b");
    assert_eq!(u.query.as_deref(), Some("x=%22y%22"));
    assert_eq!(u.fragment.as_deref(), Some("f%3Cg%3E"));
    assert_eq!(
        u.to_string(),
        "http://example.com/a%20b?x=%22y%22#f%3Cg%3E"
    );

    let u = Url::parse("http://example.com/a%20b/%2F?q=%7Bx%7D").unwrap();
    assert_eq!(u.path, "/a%20b/%2F");
    assert_eq!(u.query.as_deref(), Some("q=%7Bx%7D"));
    assert_eq!(u.query_pairs(), vec![("q".to_string(), "{x}".to_string())]);

    let u = Url::parse("http://user%40name:p%3Aw@example.com/").unwrap();
    assert_eq!(u.username, "user@name");
    assert_eq!(u.password.as_deref(), Some("p:w"));
    assert_eq!(
        u.to_string(),
        "http://user%40name:p%3Aw@example.com/"
    );
}

#[test]
fn path_normalization() {
    let u = Url::parse("http://example.com/a/b/../../c/./d/").unwrap();
    assert_eq!(u.path, "/c/d/");

    let u = Url::parse("http://example.com/a//b///c").unwrap();
    assert_eq!(u.path, "/a//b///c");

    let u = Url::parse("http://example.com/a/%2e%2E/b").unwrap();
    assert_eq!(u.path, "/b");

    let u = Url::parse("http://example.com/../../x").unwrap();
    assert_eq!(u.path, "/x");

    let u = Url::parse("http://example.com\\a\\b").unwrap();
    assert_eq!(u.host_str(), "example.com");
    assert_eq!(u.path, "/a/b");
}

#[test]
fn ipv4_ipv6_and_ports() {
    assert_eq!(Url::parse("http://127.1/").unwrap().host_str(), "127.0.0.1");
    assert_eq!(Url::parse("http://0x7f.1/").unwrap().host_str(), "127.0.0.1");
    assert_eq!(Url::parse("http://2130706433/").unwrap().host_str(), "127.0.0.1");
    assert_eq!(Url::parse("http://127.0.0.1./").unwrap().host_str(), "127.0.0.1");
    assert!(Url::parse("http://999.1/").is_err());
    assert!(Url::parse("http://example.com:bad/").is_err());
    assert!(Url::parse("http://example.com:70000/").is_err());

    let u = Url::parse("http://[::ffff:127.0.0.1]:8080/x").unwrap();
    assert_eq!(u.host_str(), "[::ffff:127.0.0.1]");
    assert_eq!(u.port, Some(8080));
    assert_eq!(u.to_string(), "http://[::ffff:127.0.0.1]:8080/x");
    assert!(Url::parse("http://[::1").is_err());
}

#[test]
fn relative_resolution_whatwg() {
    let base = Url::parse("http://a/b/c/d;p").unwrap();
    let cases = [
        ("g", "http://a/b/c/g"),
        ("./g", "http://a/b/c/g"),
        ("g/", "http://a/b/c/g/"),
        ("/g", "http://a/g"),
        ("//g", "http://g/"),
        ("?y", "http://a/b/c/d;p?y"),
        ("g?y", "http://a/b/c/g?y"),
        ("#s", "http://a/b/c/d;p#s"),
        ("g#s", "http://a/b/c/g#s"),
        ("g?y#s", "http://a/b/c/g?y#s"),
        (";x", "http://a/b/c/;x"),
        ("g;x", "http://a/b/c/g;x"),
        ("", "http://a/b/c/d;p"),
        (".", "http://a/b/c/"),
        ("./", "http://a/b/c/"),
        ("..", "http://a/b/"),
        ("../", "http://a/b/"),
        ("../g", "http://a/b/g"),
       ("../..", "http://a/"),
        ("../../g", "http://a/g"),
        ("../../../g", "http://a/g"),
        ("/./g", "http://a/g"),
        ("/../g", "http://a/g"),
        ("g.", "http://a/b/c/g."),
        (".g", "http://a/b/c/.g"),
        ("g..", "http://a/b/c/g.."),
        ("..g", "http://a/b/c/..g"),
        ("./../g", "http://a/b/g"),
        ("./g/.", "http://a/b/c/g/"),
        ("g/./h", "http://a/b/c/g/h"),
        ("g/../h", "http://a/b/c/h"),
        ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
        ("g;x=1/../y", "http://a/b/c/y"),
        ("g?y/./x", "http://a/b/c/g?y/./x"),
        ("g?y/../x", "http://a/b/c/g?y/../x"),
        ("g#s/./x", "http://a/b/c/g#s/./x"),
        ("g#s/../x", "http://a/b/c/g#s/../x"),
    ];
    for (reference, expected) in cases {
        let got = base.join(reference).unwrap().to_string();
        assert_eq!(got, expected, "reference {reference:?}");
    }
}

#[test]
fn relative_resolution_misc() {
    let base = Url::parse("https://e/dir/page?old=1#old").unwrap();
    assert_eq!(
        base.join("../next?new=2#frag").unwrap().to_string(),
        "https://e/next?new=2#frag"
    );
    assert_eq!(
        base.join("http:other/x").unwrap().to_string(),
        "http://other/x"
    );
    assert_eq!(
        base.join("//cdn.test/x").unwrap().host_str(),
        "cdn.test"
    );
    assert_eq!(base.join("").unwrap().fragment, None);
    assert_eq!(base.join("#").unwrap().to_string(), "https://e/dir/page?old=1#");
}

#[test]
fn file_and_non_special() {
    assert_eq!(Url::parse("file:///tmp/a b").unwrap().to_string(), "file:///tmp/a%20b");
    assert_eq!(
        Url::parse("file://localhost/etc/hosts").unwrap().to_string(),
        "file:///etc/hosts"
    );
    let u = Url::parse("file://server/share/x").unwrap();
    assert_eq!(u.host_str(), "server");
    assert_eq!(u.to_string(), "file://server/share/x");

    let u = Url::parse("foo:/a/b").unwrap();
    assert_eq!(u.to_string(), "foo:/a/b");
    assert!(!u.cannot_be_a_base);
    assert_eq!(u.join("c").unwrap().to_string(), "foo:/a/c");

    let u = Url::parse("foo://host/a").unwrap();
    assert_eq!(u.to_string(), "foo://host/a");
    assert_eq!(u.join("b").unwrap().to_string(), "foo://host/b");

    let u = Url::parse("mailto:user@example.com").unwrap();
    assert!(u.cannot_be_a_base);
    assert_eq!(u.to_string(), "mailto:user@example.com");
}

#[test]
fn preprocessing_and_errors() {
    let u = Url::parse(" \tHTTP://Example.com/\n").unwrap();
    assert_eq!(u.to_string(), "http://example.com/");
    assert_eq!(Url::parse("http:example.com").unwrap().to_string(), "http://example.com/");

    let errors: Vec<&str> = vec![
        "",
        "not a url",
        "http://",
        "://x",
        "http://exa mple.com/",
        "1http://example.com/",
    ];
    for raw in errors {
        let parsed: Result<Url, ParseError> = Url::parse(raw);
        assert!(parsed.is_err(), "expected error for {raw:?}");
    }
}
