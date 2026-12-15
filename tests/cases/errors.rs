//! Observe both legs of an intercepted error through real HTTP/1.1 sockets.
use crate::support::*;
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
        mpsc,
    },
    thread::sleep,
    time::{Duration, Instant},
};

#[track_caller]
fn check(response: Response, status: u16, body: &[u8]) -> Response {
    assert_eq!(response.status, status);
    assert_eq!(response.body, body);
    response
}

fn send(port: u16, request: &str) -> Response {
    let mut socket = tcp(port);
    socket.write_all(request.as_bytes()).unwrap();
    read_response(&mut socket)
}

fn upload_prefix(socket: &mut TcpStream) {
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut first = [0];
    socket.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"x");
}

#[test]
fn test_error_text_metadata() {
    let root = tempdir().unwrap();
    let (sent, receipts) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        let head = read_head(&mut socket);
        let (method, path, _) = parse_request(&head);
        assert_eq!(method, "GET");
        if path == "/" {
            socket
                .write_all(
                    b"HTTP/1.1 599 Error\r\nContent-Type: text/html; charset=us-ascii\r\n\
                ETag: \"old\"\r\nContent-Length: 5\r\nWWW-Authenticate: Basic\r\n\
                WWW-Authenticate: Bearer\r\nConnection: close\r\n\r\nother",
                )
                .unwrap();
            return;
        }

        upload_prefix(&mut socket);
        let header =
            "HTTP/1.1 413 Content Too Large\r\nContent-Length: 6\r\nConnection: close\r\n\r\n";
        match path {
            "/complete" => socket
                .write_all(format!("{header}origin").as_bytes())
                .unwrap(),
            // Waiting on upload retirement must not deadlock the proxy's discard.
            "/withheld" => socket.write_all(header.as_bytes()).unwrap(),
            "/early" => {
                socket.write_all(header.as_bytes()).unwrap();
                socket.write_all(b"origin").unwrap();
            }
            "/delayed" => {
                socket.write_all(format!("{header}or").as_bytes()).unwrap();
                sleep(Duration::from_millis(10));
                socket.write_all(b"igin").unwrap();
            }
            _ => panic!("unexpected request to {path}"),
        }
        assert_eq!(socket.read(&mut [0]).unwrap(), 0, "{path}");
        sent.send(path.to_owned()).unwrap();
    });
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "text.test";
    node.apply(&node.plan(
        host,
        &app.url,
        &[
            "--https",
            "local",
            "--error-page",
            "599,413=text:Unavailable",
        ],
    ));
    let response = check(node.get(host, "/"), 599, b"Unavailable");
    assert_eq!(
        response.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(response.header("cache-control"), Some("no-store"));
    assert_eq!(response.all("www-authenticate"), ["Basic", "Bearer"]);
    assert_eq!(response.header("etag"), None);
    assert_eq!(
        response
            .header("content-length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        response.body.len()
    );

    for path in ["/complete", "/withheld", "/early", "/delayed"] {
        let response = send(
            node.port,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: 1024\r\nConnection: close\r\n\r\nx"
            ),
        );
        check(response, 413, b"Unavailable");
        assert_eq!(receipts.recv_timeout(Duration::from_secs(4)).unwrap(), path);
    }
    assert_eq!(node.cli(&["status"])["metrics"]["attempts"], 5);
}

#[test]
fn test_error_page_during_upload() {
    let root = tempdir().unwrap();
    let (retired, receipts) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        let head = read_head(&mut socket);
        let (method, path, headers) = parse_request(&head);
        assert_eq!(method, "GET");
        // Each leg contributes a separate 30ms delay to the single access record.
        match path {
            "/" => {
                upload_prefix(&mut socket);
                sleep(Duration::from_millis(30));
                socket.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                assert_eq!(socket.read(&mut [0]).unwrap(), 0);
                retired.send(()).unwrap();
            }
            "/notice" => {
                for (name, value) in headers {
                    assert_ne!(name, "transfer-encoding");
                    if name == "content-length" {
                        assert_eq!(value, "0");
                    }
                }
                sleep(Duration::from_millis(30));
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nnotice",
                    )
                    .unwrap();
            }
            _ => panic!("unexpected request to {path}"),
        }
    });
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    node.apply(&node.plan(
        "early.test",
        &app.url,
        &["--https", "local", "--error-page", "502=/notice"],
    ));
    let before = &node.cli(&["status"])["metrics"];
    let fds = format!("/proc/{}/fd", node.child.as_ref().unwrap().id());
    let baseline = fs::read_dir(&fds).ok().map(Iterator::count);
    let start = Instant::now();
    for _ in 0..12 {
        let response = send(
            node.port,
            "GET / HTTP/1.1\r\nHost: early.test\r\nContent-Length: 4096\r\nConnection: close\r\n\r\nx",
        );
        check(response, 200, b"notice");
        receipts.recv_timeout(Duration::from_secs(2)).unwrap();
        wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
    }
    let after = &node.cli(&["status"])["metrics"];
    assert_eq!(
        after["attempts"].as_u64().unwrap() - before["attempts"].as_u64().unwrap(),
        24
    );
    assert_eq!(
        after["completed"].as_u64().unwrap() - before["completed"].as_u64().unwrap(),
        12
    );
    if let Some(baseline) = baseline {
        wait(2, || fs::read_dir(&fds).unwrap().count() <= baseline);
    }
    let elapsed = start.elapsed().as_micros();
    node.stop();
    let log = fs::read_to_string(&node.log).unwrap();
    let records: Vec<Value> = log
        .lines()
        .filter(|line| line.contains("\"microseconds\""))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 12);
    let mut sum = 0;
    for record in records {
        assert_eq!(record["status"], 200);
        let micros = record["microseconds"].as_u64().unwrap();
        assert!(micros >= 60_000, "{record}");
        sum += u128::from(micros);
    }
    assert!(sum <= elapsed);
}

#[test]
fn test_error_page_transport_failure() {
    let root = tempdir().unwrap();
    let (sent, receipts) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        let head = read_head(&mut socket);
        let (method, path, _) = parse_request(&head);
        assert_eq!(method, "GET");
        sent.send(path.to_owned()).unwrap();
        socket
            .write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 6\r\nConnection: close\r\n\r\norigin",
            )
            .unwrap();
    });
    let ca = Ca::new(root.path());
    let dns = Dns::new();
    let mut node = Node::new(
        root.path(),
        "state",
        &["--dns", &format!("127.0.0.1:{}", dns.port)],
        Some(&ca),
    );
    node.start();
    for (host, second, status, dials) in [
        (
            "tls.test",
            format!("https://mismatch.test:{}", ca.port),
            502,
            2,
        ),
        (
            "dns.test",
            format!("http://unavailable.test:{}", app.port),
            503,
            1,
        ),
    ] {
        if host == "dns.test" {
            dns.set(None);
        }
        node.apply(&node.plan(
            host,
            &app.url,
            &[
                "--https",
                "local",
                "--upstream",
                &second,
                "--retry",
                "connect-once",
                "--error-page",
                "502=/notice",
            ],
        ));
        let before = &node.cli(&["status"])["metrics"];
        check(node.get(host, "/"), status, b"");
        let after = &node.cli(&["status"])["metrics"];
        assert_eq!(
            after["attempts"].as_u64().unwrap() - before["attempts"].as_u64().unwrap(),
            2
        );
        assert_eq!(
            after["dials"].as_u64().unwrap() - before["dials"].as_u64().unwrap(),
            dials
        );
        assert_eq!(after["active"], 0);
    }
    assert!(dns.failed() > 0);
    assert_eq!(receipts.try_iter().collect::<Vec<_>>(), ["/", "/"]);
    assert!(ca.lock().orders.is_empty());
}

#[test]
fn test_error_page_is_one_clean_request() {
    let root = tempdir().unwrap();
    let (sent, receipts) = mpsc::channel();
    let page_status = Arc::new(AtomicU16::new(200));
    let selected = page_status.clone();
    let app = Server::new(move |mut socket| {
        loop {
            let head = read_head(&mut socket);
            if head.is_empty() {
                return;
            }
            let (method, path, headers) = parse_request(&head);
            sent.send((method.to_owned(), path.to_owned(), headers))
                .unwrap();
            let (status, fields, body) = match path {
                "/notice" => match selected.load(Ordering::Relaxed) {
                    101 => {
                        socket.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nContent-Length: 0\r\n\r\n").unwrap();
                        return;
                    }
                    204 => (204, "", ""),
                    code => (
                        code,
                        "Content-Type: text/plain; charset=utf-8\r\n",
                        "notice",
                    ),
                },
                "/other" => (503, "", "unavailable"),
                _ => (
                    502,
                    "X-Original: yes\r\nContent-Type: text/html; charset=us-ascii\r\n",
                    "failed",
                ),
            };
            let size = body.len();
            let payload = if method == "HEAD" { "" } else { body };
            write!(
                socket,
                "HTTP/1.1 {status} Origin\r\n{fields}Content-Length: {size}\r\n\r\n{payload}"
            )
            .unwrap();
        }
    });
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "error.test";
    node.apply(&node.plan(host, &app.url, &["--https", "local"]));
    check(node.get(host, "/"), 502, b"failed");
    node.load(json!([{
        "host": host, "https": "local",
        "routes": [{
            "prefix": "/", "upstreams": [app.url], "retry": "connect_once",
            "error_page": {"kind": "fetch", "status": 502, "path": "/notice"}
        }]
    }]));
    let before = node.cli(&["status"])["metrics"]["attempts"]
        .as_u64()
        .unwrap();
    let response = check(
        send(
            node.port,
            "GET /?sample=test HTTP/1.1\r\nHost: error.test\r\nCookie: sample=1\r\n\
        Authorization: synthetic\r\nRange: bytes=1-2\r\nConnection: close\r\n\r\n",
        ),
        200,
        b"notice",
    );
    assert_eq!(response.header("x-original"), None);
    assert_eq!(
        response.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(node.cli(&["status"])["metrics"]["attempts"], before + 2);

    let receipt = |method: &str, path: &str| {
        let (actual_method, actual_path, headers) = receipts.try_recv().unwrap();
        assert_eq!(actual_method, method);
        assert_eq!(actual_path, path);
        headers
    };
    receipt("GET", "/");
    receipt("GET", "/?sample=test");
    let page = receipt("GET", "/notice");
    assert!(
        page.iter()
            .any(|(name, value)| name == "host" && value == host)
    );
    for (name, _) in page {
        assert!(
            !matches!(
                name.as_str(),
                "cookie" | "authorization" | "range" | "transfer-encoding"
            ),
            "{name}"
        );
    }

    let head = wire(
        node.port,
        "HEAD / HTTP/1.1\r\nHost: error.test\r\nConnection: close\r\n\r\n",
    );
    assert!(head.starts_with(b"HTTP/1.1 200"));
    let (_, body) = std::str::from_utf8(&head)
        .unwrap()
        .split_once("\r\n\r\n")
        .unwrap();
    assert_eq!(body, "");
    receipt("HEAD", "/");
    receipt("HEAD", "/notice");
    check(node.get(host, "/other"), 503, b"unavailable");
    receipt("GET", "/other");
    check(
        send(
            node.port,
            "POST / HTTP/1.1\r\nHost: error.test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ),
        502,
        b"failed",
    );
    receipt("POST", "/");

    page_status.store(502, Ordering::Relaxed);
    node.stop();
    node.start();
    check(node.get(host, "/"), 502, b"notice");
    check(node.get(host, "/notice"), 502, b"notice");
    receipt("GET", "/");
    receipt("GET", "/notice");
    receipt("GET", "/notice");
    assert!(receipts.try_recv().is_err());

    for value in ["https://other.test", "502=//other.test", "502=/path?arg"] {
        node.expect(
            &["plan", "--host", host, "--error-page", value],
            "invalid_input",
        );
    }
    for (value, expected) in [("off", b"failed"), ("502=/notice", b"notice")] {
        let plan = node.cli(&["plan", "--host", host, "--error-page", value]);
        node.apply(plan["plan_id"].as_str().unwrap());
        check(node.get(host, "/"), 502, expected);
        receipt("GET", "/");
        if value != "off" {
            receipt("GET", "/notice");
        }
    }
    for (status, expected) in [(204, 204), (101, 502)] {
        page_status.store(status, Ordering::Relaxed);
        check(node.get(host, "/"), expected, b"");
        receipt("GET", "/");
        receipt("GET", "/notice");
    }
    wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
    assert!(receipts.try_recv().is_err());
}
