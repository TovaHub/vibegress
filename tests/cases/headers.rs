//! Exercise selection and header translation through the published listener.
use crate::support::*;
use std::{
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex, mpsc},
};

fn local(root: &Path, host: &str, url: &str) -> Node {
    let mut node = Node::new(root, "state", &[], None);
    node.start();
    node.apply(&node.plan(host, url, &["--https", "local"]));
    node
}

fn exchange(port: u16, data: impl AsRef<[u8]>) -> Response {
    read_response(&mut wire(port, data).as_slice())
}

#[test]
fn http10_requires_explicit_host() {
    let root = tempdir().unwrap();
    let app = Origin::new("legacy");
    let host = "legacy.test";
    let get = b"GET / HTTP/1.0\r\nHost: legacy.test\r\n\r\n";
    let mut default = local(root.path(), host, &app.url);
    assert_eq!(exchange(default.port, get).status, 400);
    default.stop();

    let mut node = Node::new(root.path(), "state", &["--http10"], None);
    node.start();
    for (fields, status) in [
        ("", 400),
        ("Host: other.test\r\n", 404),
        ("Host: legacy.test\r\nHost: other.test\r\n", 400),
    ] {
        let data = format!("GET / HTTP/1.0\r\n{fields}\r\n");
        assert_eq!(exchange(node.port, data).status, status);
    }
    assert!(app.seen().is_empty());
    assert_eq!(exchange(node.port, get).body, b"legacy");
    let reply = wire(
        node.port,
        b"GET /trail HTTP/1.0\r\nHost: legacy.test\r\nTE: trailers\r\n\
          Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
    );
    assert!(reply.starts_with(b"HTTP/1.0 200 "));
    assert!(reply.ends_with(b"\r\n\r\nabc"));
    let lower = String::from_utf8(reply).unwrap().to_ascii_lowercase();
    for field in ["transfer-encoding:", "trailer:", "x-end:"] {
        assert!(!lower.contains(field));
    }
    let seen = app.seen();
    assert_eq!(seen.len(), 2);
    assert!(
        !seen[1]
            .1
            .iter()
            .any(|(key, _)| matches!(key.as_str(), "te" | "upgrade"))
    );
    let post = b"POST /trail HTTP/1.0\r\nHost: legacy.test\r\nContent-Length: 7\r\n\r\nabc\r\n\r\n";
    assert_eq!(exchange(node.port, post).body, b"seen");
    assert_eq!(app.upload(), ["abc"]);
}

fn fields<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .collect()
}

#[test]
fn test_long_prefix() {
    let root = tempdir().unwrap();
    let short = Origin::new("short");
    let long = Origin::new("long");
    let host = "long.test";
    let prefix = format!("/{}", "a".repeat(300));
    let node = local(root.path(), host, &short.url);
    node.apply(&node.plan(host, &long.url, &["--prefix", &prefix]));
    for suffix in ["", "/child", "?query=1"] {
        let response = node.get(host, &format!("{prefix}{suffix}"));
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"long");
    }
    assert_eq!(node.get(host, &format!("{prefix}x")).body, b"short");
    assert_eq!(node.get(host, &prefix[..prefix.len() - 1]).body, b"short");
}

#[test]
fn test_raw_target_and_names() {
    let root = tempdir().unwrap();
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let apps = ["0", "1", "2"].map(Origin::new);
    let sites = ["*.test", "*.a.test", "app.a.test"]
        .into_iter()
        .zip(&apps)
        .map(|(host, app)| {
            json!({
                "host": host, "https": "local",
                "routes": [{"prefix": "/", "upstreams": [app.url]}]
            })
        })
        .collect();
    node.load(Value::Array(sites));
    assert_eq!(node.get("A.TEST.", "/").body, b"0");
    assert_eq!(node.get("child.a.test", "/").body, b"1");
    assert_eq!(node.get("too.many.a.test", "/").status, 404);
    for path in [
        "/aa/bb",
        "/xy//a/./%2Fb",
        "/x/../y/%3F?q=1%2B2",
        "/go/http://a.test/x",
        "/path%3Fstill-path",
        "/aa//%41?v=2",
        "/%25%2f%AF?q=%",
    ] {
        assert_eq!(node.get("APP.a.Test.", path).body, b"2");
        assert_eq!(apps[2].seen().last().unwrap().0, path);
    }
    let before = apps[2].seen().len();
    for path in ["/foo/bar%", "/foo/bar%1", "/%GG", "/%2?value=0", "/a%/b"] {
        assert_eq!(node.get("app.a.test", path).status, 400, "{path}");
    }
    for target in [
        "http://other.test/x HTTP/1.1",
        "http://app.a.test/x HTTP/1.0",
    ] {
        let raw = format!("GET {target}\r\nHost: app.a.test\r\nConnection: close\r\n\r\n");
        assert_eq!(exchange(node.port, raw).status, 400, "{target}");
    }
    assert_eq!(apps[2].seen().len(), before);
}

#[test]
fn test_ingress_address() {
    let root = tempdir().unwrap();
    let app = Origin::new("address");
    let host = "address.test";
    let mut node = local(root.path(), host, &app.url);
    let check = |node: &Node, extra: &[u8], expected: &str| {
        let mut raw = b"GET / HTTP/1.1\r\nHost: address.test\r\nConnection: close\r\n\
            X-Forwarded-For: 192.0.2.1\r\nX-Forwarded-For: 127.0.0.1\r\n"
            .to_vec();
        raw.extend_from_slice(extra);
        raw.extend_from_slice(b"\r\n");
        assert_eq!(exchange(node.port, raw).status, 200);
        let seen = app.seen();
        let headers = &seen.last().unwrap().1;
        assert_eq!(fields(headers, "x-forwarded-for"), [expected]);
        assert!(
            !headers
                .iter()
                .any(|(name, _)| matches!(name.as_str(), "x-real-ip" | "x-real-ip-custom"))
        );
    };
    check(&node, b"X-Real-IP: 192.0.2.10\r\n", "127.0.0.1");
    node.stop();
    node.args.extend(["--trust".into(), "127.0.0.1/32".into()]);
    node.start();
    check(&node, b"", "192.0.2.1");
    check(
        &node,
        b"X-Forwarded-For: 192.0.2.2, 127.0.0.1\r\n",
        "192.0.2.2",
    );
    check(&node, b"X-Forwarded-For: invalid\r\n", "127.0.0.1");
    check(&node, b"X-Forwarded-For: \xff\r\n", "127.0.0.1");
    node.stop();
    node.args.push("--single-hop".into());
    node.start();
    check(&node, b"", "127.0.0.1");
    node.stop();
    node.args
        .extend(["--client-ip-header".into(), "X-Real-IP-Custom".into()]);
    node.start();
    check(&node, b"", "127.0.0.1");
    check(&node, b"X-Real-IP-Custom: 192.0.2.7\r\n", "192.0.2.7");
    node.expect(
        &[
            "plan",
            "--host",
            host,
            "--upstream",
            &app.url,
            "--cookie-field",
            "request:a=X-Real-IP-Custom",
        ],
        "invalid_input",
    );
}

#[test]
fn test_repeated_request_fields() {
    let root = tempdir().unwrap();
    let app = Origin::new("accepted");
    let node = local(root.path(), "repeat.test", &app.url);
    let start = "GET / HTTP/1.1\r\nHost: repeat.test\r\nConnection: close\r\n";
    for field in [
        "Authorization",
        "Proxy-Authorization",
        "If-Range",
        "Content-Range",
        "If-Modified-Since",
        "If-Unmodified-Since",
        "If-Match",
        "If-None-Match",
        "Expect",
    ] {
        let raw = format!(
            "{start}{field}: first\r\n{}: second\r\n\r\n",
            field.to_ascii_lowercase()
        );
        assert_eq!(exchange(node.port, raw).status, 400, "{field}");
    }
    assert!(app.seen().is_empty());
    let raw = format!(
        "{start}Cookie: one=1\r\nCookie: two=2\r\n\
        X-Repeat: first\r\nX-Repeat: second\r\n\r\n"
    );
    assert_eq!(exchange(node.port, raw).status, 200);
    let seen = app.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(fields(&seen[0].1, "cookie"), ["one=1; two=2"]);
    assert_eq!(fields(&seen[0].1, "x-repeat"), ["first", "second"]);
}

#[test]
fn test_cookie_fields() {
    let root = tempdir().unwrap();
    let (tx, observed) = mpsc::channel();
    let options = Arc::new(Mutex::new(""));
    let attributes = Arc::clone(&options);
    let app = Server::new(move |mut socket| {
        tx.send(parse_request(&read_head(&mut socket)).2).unwrap();
        let options = *attributes.lock().unwrap();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nX-Result: replace\r\n\
            Set-Cookie: other=unchanged; Path=/\r\n\
            Set-Cookie: sample=blue; Path=/{options}\r\n\
            Content-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
    });
    let host = "cookie.test";
    let mut node = local(root.path(), host, &app.url);
    for bad in [
        "request:=X-Demo",
        "request:a=Host",
        "request:a=X-Forwarded-For",
        "request:a=X-Real-IP",
        "request:a=X-Invalid Field",
        "other:a=X-Attr",
    ] {
        node.expect(
            &["plan", "--host", host, "--cookie-field", bad],
            "invalid_input",
        );
    }
    node.expect(
        &[
            "plan",
            "--host",
            host,
            "--cookie-field",
            "request:a=X-Key",
            "--cookie-field",
            "request:b=x-key",
        ],
        "invalid_input",
    );
    node.apply(&node.plan(
        host,
        &app.url,
        &[
            "--prefix",
            "/mapped",
            "--cookie-field",
            "request:sample=X-Selected",
            "--cookie-field",
            "response:sample=X-Result",
        ],
    ));
    node.stop();
    node.start();
    for (path, value, expected, attrs, result) in [
        ("/", "sample=v", Some("replace"), "", Some("replace")),
        (
            "/mapped",
            "missing; =zero; sample=a,b=c; sample=two",
            Some("a,b=c"),
            "",
            Some("blue"),
        ),
        (
            "/mapped",
            "sample; sample=one",
            Some("one"),
            "",
            Some("blue"),
        ),
        (
            "/mapped",
            "sample=b, c=d; e=f",
            Some("b, c=d"),
            "",
            Some("blue"),
        ),
        (
            "/mapped",
            "Sample=capital; other=two",
            None,
            "",
            Some("blue"),
        ),
        ("/mapped", "sample=v", Some("v"), "; hTtPoNlY", None),
        (
            "/mapped",
            "sample=v",
            Some("v"),
            "; Secure; SameSite=Strict",
            None,
        ),
    ] {
        *options.lock().unwrap() = attrs;
        let raw = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nCookie: {value}\r\n\
            X-Selected: replace\r\nConnection: close\r\n\r\n"
        );
        let response = exchange(node.port, raw);
        assert_eq!(response.status, 200);
        let headers = observed.try_recv().unwrap();
        assert_eq!(fields(&headers, "x-selected"), expected.as_slice());
        assert_eq!(response.all("x-result"), result.as_slice());
        assert_eq!(
            response.all("set-cookie"),
            [
                "other=unchanged; Path=/",
                &format!("sample=blue; Path=/{attrs}")
            ]
        );
    }
    node.apply(&node.plan(
        host,
        &app.url,
        &["--prefix", "/mapped", "--cookie-field", "off"],
    ));
    assert_eq!(
        node.get(host, "/mapped").header("x-result"),
        Some("replace")
    );
    node.stop();
    assert!(
        !std::fs::read_to_string(&node.log)
            .unwrap()
            .contains("a,b=c")
    );
}

#[test]
fn test_upstream_method() {
    let root = tempdir().unwrap();
    let (tx, methods) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        let head = read_head(&mut socket);
        let (method, path, headers) = parse_request(&head);
        let size = fields(&headers, "content-length")
            .first()
            .map_or(0, |s| s.parse().unwrap());
        let mut data = vec![0; size];
        socket.read_exact(&mut data).unwrap();
        tx.send((method.to_owned(), path.to_owned(), data)).unwrap();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            method.len()
        )
        .unwrap();
        if method != "HEAD" {
            socket.write_all(method.as_bytes()).unwrap();
        }
    });
    let host = "upstream-method.test";
    let mut node = local(root.path(), host, &app.url);
    for bad in ["CONNECT", "HEAD", "q=POST,POST", "=PUT", "get post", "q="] {
        node.expect(
            &["plan", "--host", host, "--upstream-method", bad],
            "invalid_input",
        );
    }
    let change = |node: &Node, rule: &str| {
        node.apply(&node.plan(
            host,
            &app.url,
            &["--prefix", "/api", "--upstream-method", rule],
        ));
    };
    change(&node, "verb=POST,PUT");
    node.stop();
    node.start();
    for path in [
        "/api",
        "/api?verb=DELETE",
        "/api?verb=POST&verb=PUT",
        "/api?verb=%50OST",
    ] {
        assert_eq!(node.get(host, path).status, 400, "{path}");
    }
    assert!(methods.try_recv().is_err());
    for (path, method) in [("/api/v1?t=1&verb=PUT", "PUT"), ("/api2", "GET")] {
        let response = node.get(host, path);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, method.as_bytes());
    }
    let raw = format!("HEAD /api HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    let bytes = wire(node.port, raw);
    let mut rest = bytes.as_slice();
    assert!(read_head(&mut rest).starts_with("HTTP/1.1 200 "));
    assert!(rest.is_empty());

    change(&node, "PUT");
    let post = format!(
        "POST /api HTTP/1.1\r\nHost: {host}\r\nContent-Length: 7\r\nConnection: close\r\n\r\npayload"
    );
    assert_eq!(exchange(node.port, post).body, b"PUT");
    for (method, path, data) in [
        ("PUT", "/api/v1?t=1&verb=PUT", ""),
        ("GET", "/api2", ""),
        ("HEAD", "/api", ""),
        ("PUT", "/api", "payload"),
    ] {
        let actual = methods.try_recv().unwrap();
        assert_eq!(
            actual,
            (method.to_owned(), path.to_owned(), data.as_bytes().to_vec())
        );
    }
    assert!(methods.try_recv().is_err());
    change(&node, "off");
    let response = node.get(host, "/api");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"GET");
    assert_eq!(methods.try_recv().unwrap().0, "GET");

    // The original POST remains non-retryable when mapped to a GET.
    let (_offline, port) = offline_origin();
    let url = format!("http://127.0.0.1:{port}");
    node.apply(&node.plan(
        host,
        &url,
        &[
            "--upstream",
            &app.url,
            "--retry",
            "connect-once",
            "--upstream-method",
            "GET",
        ],
    ));
    let attempts = || {
        node.cli(&["status"])["metrics"]["attempts"]
            .as_u64()
            .unwrap()
    };
    let before = attempts();
    let post = format!(
        "POST / HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    assert_eq!(exchange(node.port, post).status, 502);
    assert_eq!(attempts(), before + 1);
    assert!(methods.try_recv().is_err());
}

#[test]
fn test_translated_fields() {
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let mut node = Node::new(root.path(), "state", &[], Some(&ca));
    node.start();
    let (tx, seen) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        while let Ok(1) = socket.peek(&mut [0]) {
            tx.send(parse_request(&read_head(&mut socket)).2).unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 103 Early Hints\r\nLink: </example>\r\n\r\n\
                HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\
                Upgrade: websocket\r\nConnection: Upgrade\r\n\r\nok",
                )
                .unwrap();
        }
    });
    let host = "fields.test";
    node.apply(&node.plan(host, &app.url, &[]));
    node.ready(host);
    let authority = format!("{host}:{}", node.tls);
    let mut h2 = H2::new(node.connect(host, true).unwrap());
    let extra = [
        ("host", authority.as_str()),
        ("cookie", "a=b"),
        ("cookie", "c=d"),
        ("cookie", "e=f,g"),
    ];
    for (headers, cookies) in [(&[][..], None), (&extra[..], Some("a=b; c=d; e=f,g"))] {
        let resp = h2.get(&authority, "/", headers);
        assert_eq!(resp.status, 200);
        assert!(resp.header("upgrade").is_none());
        assert!(resp.header("connection").is_none());
        assert_eq!(resp.body, b"ok");
        let request = seen.try_recv().unwrap();
        assert_eq!(fields(&request, "host"), [authority.as_str()]);
        assert_eq!(fields(&request, "cookie"), cookies.as_slice());
    }
    drop(h2);
    let mut config = tls_config(&ca.root, false);
    config.alpn_protocols = vec![b"not-supported".to_vec()];
    let mut client =
        rustls::ClientConnection::new(Arc::new(config), host.try_into().unwrap()).unwrap();
    let failure = client.complete_io(&mut tcp(node.tls)).unwrap_err();
    assert!(
        matches!(
            failure
                .get_ref()
                .and_then(|e| e.downcast_ref::<rustls::Error>()),
            Some(rustls::Error::AlertReceived(
                rustls::AlertDescription::NoApplicationProtocol
            ))
        ),
        "{failure:?}"
    );
    assert!(seen.try_recv().is_err());
}
