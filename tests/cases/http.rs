use crate::support::*;
use std::{
    fs,
    io::{BufReader, Read, Write},
    net::Shutdown,
    sync::mpsc,
    time::{Duration, Instant},
};

fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[test]
fn test_http() {
    let root = tempdir().unwrap();
    let original = Origin::new("original");
    let other = Origin::new("other");
    let new = Origin::new("new");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let wildcard = json!({"host": "*.test", "https": "local", "routes": [
        {"prefix": "/", "upstreams": [other.url]}
    ]});
    let exact = json!({"host": "a.test", "https": "local", "routes": [
        {"prefix": "/api", "upstreams": [new.url]},
        {"prefix": "/", "upstreams": [original.url]}
    ]});
    for sites in [json!([wildcard, exact]), json!([exact, wildcard])] {
        node.load(sites);
        assert_eq!(node.get("a.test", "/api/v").body, b"new");
        assert_eq!(node.get("a.test", "/apix").body, b"original");
        assert_eq!(node.get("missing.a.test", "/").status, 404);
        assert_eq!(node.get("b.test", "/").body, b"other");
    }

    let path = "/api%2Fv?q=a%2Bb";
    let direct = wire(
        node.port,
        format!(
            "GET {path} HTTP/1.1\r\nHost: a.test:8080\r\n\
        X-Forwarded-For: 192.0.2.2\r\nConnection: X-Remove, close\r\nX-Remove: bad\r\n\r\n"
        ),
    );
    assert!(direct.starts_with(b"HTTP/1.1 200 "));
    let (seen, headers) = original.seen().pop().unwrap();
    assert_eq!(seen, path);
    assert_eq!(field(&headers, "host"), Some("a.test:8080"));
    assert_eq!(field(&headers, "x-forwarded-for"), Some("127.0.0.1"));
    assert_eq!(field(&headers, "x-remove"), None);
    assert_eq!(node.get("a.test", "/empty").status, 204);
    let head = wire(
        node.port,
        b"HEAD / HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n",
    );
    assert!(head.starts_with(b"HTTP/1.1 200 ") && head.ends_with(b"\r\n\r\n"));

    for te in ["TE: trailers\r\n", ""] {
        let raw = wire(
            node.port,
            format!("GET /trail HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n{te}\r\n"),
        );
        let raw = String::from_utf8(raw).unwrap().to_ascii_lowercase();
        assert_eq!(raw.matches("set-cookie:").count(), 2);
        assert!(!raw.contains("x-hop:"));
        assert_eq!(raw.contains("x-end: done"), !te.is_empty(), "{raw}");
    }
    let post = wire(
        node.port,
        b"POST /trail HTTP/1.1\r\nHost: a.test\r\nTransfer-Encoding: chunked\r\n\
        Trailer: X-End\r\nConnection: close\r\n\r\n3\r\nabc\r\n0\r\nX-End: yes\r\n\r\n",
    );
    assert!(post.starts_with(b"HTTP/1.1 200 OK"));
    assert!(original.upload().iter().any(|line| line == "x-end: yes"));

    // Preserve the response head and signal premature EOF to the client.
    let cut = wire(
        node.port,
        b"GET /cut HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n",
    );
    let cut = String::from_utf8(cut).unwrap();
    let (head, body) = cut.split_once("\r\n\r\n").expect("missing /cut headers");
    assert!(
        head.starts_with("HTTP/1.1 200 "),
        "{head:?}, origin received /cut: {}",
        original.seen().iter().any(|(path, _)| path == "/cut")
    );
    assert!(head.to_ascii_lowercase().contains("content-length: 50"));
    assert_eq!(body, "small");

    let mut client = tcp(node.port);
    client.write_all(b"POST /early HTTP/1.1\r\nHost: a.test\r\nContent-Length: 9999\r\nExpect: 100-continue\r\n\r\n").unwrap();
    assert!(read_head(&mut client).starts_with("HTTP/1.1 100 Continue"));
    client.write_all(b"x").unwrap();
    assert!(read_head(&mut client).starts_with("HTTP/1.1 413 "));
    drop(client);
    let duplicate = wire(
        node.port,
        b"GET / HTTP/1.1\r\nHost: a.test\r\nHost: b.test\r\nConnection: close\r\n\r\n",
    );
    assert!(duplicate.starts_with(b"HTTP/1.1 400 "));

    node.stop();
    node.args.extend(["--trust".into(), "127.0.0.1/32".into()]);
    node.start();
    node.apply(&node.plan("a.test", &original.url, &["--https", "front"]));
    let trusted = wire(
        node.port,
        b"GET / HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\
        X-Forwarded-For: 192.0.2.1, 192.0.2.2, 127.0.0.1\r\nX-Forwarded-Proto: https\r\n\r\n",
    );
    assert!(trusted.starts_with(b"HTTP/1.1 200 "));
    let (_, headers) = original.seen().pop().unwrap();
    assert_eq!(field(&headers, "x-forwarded-for"), Some("192.0.2.2"));
    assert_eq!(field(&headers, "x-forwarded-proto"), Some("https"));
    node.stop();
}

#[test]
fn test_pipelined_metadata() {
    let root = tempdir().unwrap();
    let app = Origin::new("next");
    let mut node = Node::new(root.path(), "state", &["--trust", "127.0.0.1/32"], None);
    node.start();
    node.apply(&node.plan("client.test", &app.url, &["--https", "local"]));
    let raw = wire(
        node.port,
        b"GET /empty HTTP/1.1\r\nHost: client.test\r\nConnection: X-One\r\n\
        Connection: X-Two, KeEp-AlIvE\r\nX-One: 1\r\nX-Two: 2\r\nX-Forwarded-For: 192.0.2.5\r\n\r\n\
        GET / HTTP/1.1\r\nHost: client.test\r\nConnection: ClOsE\r\n\r\n",
    );
    let raw = String::from_utf8(raw).unwrap();
    let (first, second) = raw.split_once("\r\n\r\n").unwrap();
    assert!(first.starts_with("HTTP/1.1 204 "));
    assert!(!first.to_ascii_lowercase().contains("transfer-encoding"));
    assert!(second.starts_with("HTTP/1.1 200 "));
    assert!(second.ends_with("\r\n\r\nnext"));
    let seen = app.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(field(&seen[0].1, "x-forwarded-for"), Some("192.0.2.5"));
    assert_eq!(field(&seen[1].1, "x-forwarded-for"), Some("127.0.0.1"));
    assert_eq!(field(&seen[0].1, "x-one"), None);
    assert_eq!(field(&seen[0].1, "x-two"), None);
    node.stop();
}

#[test]
fn upgrade_requires_route_and_matching_reply() {
    let root = tempdir().unwrap();
    let app = Server::new(|mut stream| {
        let head = read_head(&mut stream);
        let (_, path, fields) = parse_request(&head);
        if field(&fields, "upgrade").is_none() && path != "/unsolicited" {
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
            return;
        }
        let protocol = match path {
            "/mismatch" => "websocket",
            "/ambiguous" => "echo, websocket",
            _ => "echo",
        };
        write!(
            stream,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {protocol}\r\nConnection: Upgrade\r\n\r\n"
        )
        .unwrap();
        if path == "/" {
            assert_eq!(field(&fields, "upgrade"), Some("echo"));
            let mut bytes = [0; 4];
            stream.read_exact(&mut bytes).unwrap();
            stream.write_all(&bytes).unwrap();
        }
    });
    let host = "upgrade.test";
    let mut node = Node::new(root.path(), "state", &["--max-fails", "0"], None);
    node.start();
    node.apply(&node.plan(host, &app.url, &["--https", "local"]));
    let open = |node: &Node, path: &str| {
        let mut stream = tcp(node.port);
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: Echo\r\n\r\n"
        )
        .unwrap();
        (read_head(&mut stream), stream)
    };
    assert!(open(&node, "/").0.starts_with("HTTP/1.1 204 "));
    for invalid in [
        "",
        "h2c",
        "H2",
        "bad protocol",
        "echo,bar",
        "websocket",
        "Off",
        "h2c/1",
        "WebSocket/2",
        "off/1",
        "/1",
        "echo/",
        "echo/1/2",
        "a/b:c",
        "a/b\tc",
        "a/\u{1f}",
        "a/é",
        &"a".repeat(129),
    ] {
        node.expect(
            &["plan", "--host", host, "--upgrade-protocol", invalid],
            "invalid_input",
        );
    }
    node.apply(&node.plan(host, &app.url, &["--upgrade-protocol", "echo"]));
    node.stop();
    node.start();
    for path in ["/mismatch", "/ambiguous"] {
        assert!(open(&node, path).0.starts_with("HTTP/1.1 502 "), "{path}");
    }
    assert_eq!(node.get(host, "/unsolicited").status, 502);
    let (head, mut open_before_edit) = open(&node, "/");
    assert!(head.starts_with("HTTP/1.1 101 "));
    assert!(head.to_ascii_lowercase().contains("\r\nupgrade: echo\r\n"));
    node.apply(&node.plan(host, &app.url, &["--upgrade-protocol", "off"]));
    assert!(open(&node, "/").0.starts_with("HTTP/1.1 204 "));
    open_before_edit.write_all(b"live").unwrap();
    let mut data = [0; 4];
    open_before_edit.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"live");
}

#[test]
fn versioned_upgrade() {
    let root = tempdir().unwrap();
    let app = Server::new(|mut stream| {
        let head = read_head(&mut stream);
        let (_, path, fields) = parse_request(&head);
        if path == "/duplicate" {
            assert!(field(&fields, "upgrade").is_none());
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
            return;
        }
        assert_eq!(field(&fields, "upgrade"), Some("echo/v1"));
        let reply = match path {
            "/missing" => "",
            "/mismatch" => "Upgrade: Echo/V2\r\n",
            "/repeated" => "Upgrade: Echo/V1\r\nUpgrade: Echo/V1\r\n",
            _ => "Upgrade: ECHO/V1\r\n",
        };
        write!(
            stream,
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n{reply}\r\nhi"
        )
        .unwrap();
        if path == "/" {
            let mut data = [0; 4];
            stream.read_exact(&mut data).unwrap();
            stream.write_all(&data).unwrap();
        }
    });
    let host = "version.test";
    let mut node = Node::new(root.path(), "state", &["--max-fails", "0"], None);
    node.start();
    node.plan(
        host,
        &app.url,
        &["--https", "local", "--upgrade-protocol", "TLS/1.2"],
    );
    node.apply(&node.plan(
        host,
        &app.url,
        &["--https", "local", "--upgrade-protocol", "Echo/v1"],
    ));
    let open = |path: &str| {
        let mut stream = tcp(node.port);
        let extra = if path == "/duplicate" {
            "Upgrade: Echo/V1\r\n"
        } else {
            ""
        };
        write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: echo/V1\r\n{extra}\r\n").unwrap();
        (read_head(&mut stream), stream)
    };
    assert!(open("/duplicate").0.starts_with("HTTP/1.1 204 "));
    for path in ["/missing", "/mismatch", "/repeated"] {
        assert!(open(path).0.starts_with("HTTP/1.1 502 "), "{path}");
    }
    let (head, mut stream) = open("/");
    assert!(head.starts_with("HTTP/1.1 101 "));
    assert!(
        head.to_ascii_lowercase()
            .contains("\r\nupgrade: echo/v1\r\n")
    );
    let mut data = [0; 4];
    stream.read_exact(&mut data[..2]).unwrap();
    assert_eq!(&data[..2], b"hi");
    stream.write_all(b"ping").unwrap();
    stream.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"ping");
}

fn assert_upgrade_counts(log: &str, total: usize, sent: usize, received: usize) {
    let mut upgrades = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["status"] == 101);
    let event = upgrades.next().unwrap();
    assert_eq!(event["upgrade_sent"], total);
    assert_eq!(event["connection"], "upgrade");
    assert_eq!(event["sent"], sent);
    assert_eq!(event["received"], received);
    assert!(upgrades.next().is_none());
}

#[test]
fn test_upgrade_and_limits() {
    let root = tempdir().unwrap();
    let original = Origin::new("original");
    let other = Origin::new("other");
    let mut node = Node::new(
        root.path(),
        "state",
        &["--connections", "4", "--drain-seconds", "1"],
        None,
    );
    node.start();
    node.apply(&node.plan("a.test", &original.url, &["--https", "local"]));
    let mut client = tcp(node.port);
    let packet = b"\x81\x81\x00\x00\x00\x00x";
    // One write exercises upgrade bytes buffered with the incoming request.
    let mut opening = websocket_request("a.test", "/upgrade");
    opening.extend_from_slice(packet);
    client.write_all(&opening).unwrap();
    let head = read_head(&mut client);
    assert!(head.starts_with("HTTP/1.1 101 "));
    let mut frames = [0; 6];
    client.read_exact(&mut frames).unwrap();
    assert_eq!(&frames, b"\x81\x01a\x81\x01x");
    node.apply(&node.plan("a.test", &other.url, &[]));
    client.write_all(packet).unwrap();
    client.read_exact(&mut frames[..3]).unwrap();
    assert_eq!(&frames[..3], b"\x81\x01x");
    let sockets: Vec<_> = (0..6).map(|_| tcp(node.port)).collect();
    wait(12, || {
        node.cli(&["status"])["metrics"]["saturated"]
            .as_u64()
            .unwrap()
            > 0
    });
    drop(sockets);
    let start = Instant::now();
    node.stop();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    let log = fs::read_to_string(&node.log).unwrap();
    let summary: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(summary["event"], "shutdown");
    assert!(summary["forced_tasks"].as_u64().unwrap() >= 1);
    assert_upgrade_counts(&log, head.len() + 9, 9, packet.len() * 2);
}

#[test]
fn test_upgrade_origin_half_close() {
    let root = tempdir().unwrap();
    let (sender, receiver) = mpsc::channel();
    let app = Server::new(move |mut stream| {
        read_head(&mut stream);
        stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
            Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n\x88\x00").unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut frame = [0; 6];
        stream.read_exact(&mut frame).unwrap();
        sender.send(frame).unwrap();
    });
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    node.apply(&node.plan("half.test", &app.url, &["--https", "local"]));
    let mut client = tcp(node.port);
    client
        .write_all(&websocket_request("half.test", "/"))
        .unwrap();
    let mut response = Vec::new();
    client.read_to_end(&mut response).unwrap();
    assert!(response.starts_with(b"HTTP/1.1 101 "));
    assert!(response.ends_with(b"\r\n\r\n\x88\x00"));
    assert_eq!(node.cli(&["status"])["metrics"]["active"], 1);
    let close = b"\x88\x80abcd";
    client.write_all(close).unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    assert_eq!(
        &receiver.recv_timeout(Duration::from_secs(3)).unwrap(),
        close
    );
    wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
    node.stop();
    let log = fs::read_to_string(&node.log).unwrap();
    assert_upgrade_counts(&log, response.len(), 2, close.len());
}

#[test]
fn test_drain_keepalive() {
    let root = tempdir().unwrap();
    let app = Origin::new("done");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    node.apply(&node.plan("end.test", &app.url, &["--https", "local"]));
    let mut client = tcp(node.port);
    client
        .write_all(b"GET /stream HTTP/1.1\r\nHost: end.test\r\n\r\n")
        .unwrap();
    assert!(read_head(&mut client).starts_with("HTTP/1.1 200 "));
    let mut prefix = [0; 9];
    client.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"data: 1\n\n");
    node.terminate();
    wait(12, || !node.state.join("admin.sock").exists());
    app.resume();
    let mut rest = Vec::new();
    client.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"done");
    assert!(finish(node.child.as_mut().unwrap(), 5).success());
}

#[test]
fn test_slow_sink_and_framing() {
    let root = tempdir().unwrap();
    let app = Origin::new("original");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.slow_sink = true;
    node.start();
    node.apply(&node.plan("a.test", &app.url, &["--https", "local"]));
    let before = app.seen().len();
    let raw = wire(
        node.port,
        b"GET / HTTP/1.1\r\nHost: a.test\r\nMissing-Delimiter\r\nConnection: close\r\n\r\n",
    );
    assert!(raw.starts_with(b"HTTP/1.1 400 "));
    assert_eq!(app.seen().len(), before);
    let mut conn = BufReader::new(tcp(node.port));
    let capacity = node.cli(&["status"])["metrics"]["log_capacity"]
        .as_u64()
        .unwrap();
    for _ in 0..capacity + 1600 {
        conn.get_mut()
            .write_all(b"GET / HTTP/1.1\r\nHost: unknown.test\r\n\r\n")
            .unwrap();
        assert_eq!(read_response(&mut conn).status, 404);
    }
    assert!(
        node.cli(&["status"])["metrics"]["log_drops"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(node.get("a.test", "/").body, b"original");
    drop(conn);
    node.stop();
}
