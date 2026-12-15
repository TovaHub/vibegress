//! HTTP/1 exchange boundaries and progress across a real proxy process.

use crate::support::*;
use aws_lc_rs::digest::{SHA256, digest as hash};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

fn publish(dir: &TempDir, host: &str, app: &Server, ca: Option<&Ca>) -> Node {
    let mut node = Node::new(dir.path(), "state", &[], ca);
    node.start();
    let mode = if ca.is_some() { "auto" } else { "local" };
    node.apply(&node.plan(host, &app.url, &["--https", mode]));
    if ca.is_some() {
        node.ready(host);
    }
    node
}

fn pattern(len: usize) -> Vec<u8> {
    (0..=255).cycle().take(len).collect()
}

fn ok(sock: &mut TcpStream, bytes: &[u8]) {
    write!(
        sock,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    )
    .unwrap();
    sock.write_all(bytes).unwrap();
}

fn chunked_method(head: &str) -> &str {
    let (method, _, headers) = parse_request(head);
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "transfer-encoding" && v == "chunked")
    );
    method
}

#[derive(Default)]
pub(super) struct Capture {
    pub chunks: Vec<Vec<u8>>,
    pub trailers: Vec<(String, String)>,
}

// Capture actual upstream chunk boundaries before returning a response. Reading
// the whole request through a high-level HTTP client would lose that evidence.
pub(super) fn capture_upload() -> (Server, Arc<Mutex<Capture>>) {
    let capture = Arc::new(Mutex::new(Capture::default()));
    let observed = capture.clone();
    let app = Server::new(move |socket| {
        let mut reader = BufReader::new(socket);
        loop {
            let head = read_head(&mut reader);
            if head.is_empty() {
                break;
            }
            assert_eq!(chunked_method(&head), "POST");
            let mut line = String::new();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                let size = usize::from_str_radix(line.trim_end(), 16).unwrap();
                if size == 0 {
                    break;
                }
                let mut chunk = vec![0; size];
                reader.read_exact(&mut chunk).unwrap();
                let mut end = [0; 2];
                reader.read_exact(&mut end).unwrap();
                assert_eq!(&end, b"\r\n");
                observed.lock().unwrap().chunks.push(chunk);
            }
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                observed
                    .lock()
                    .unwrap()
                    .trailers
                    .push((name.to_ascii_lowercase(), value.trim().to_owned()));
            }
            ok(reader.get_mut(), b"ok");
        }
    });
    (app, capture)
}

#[test]
fn test_h1_upload_batches() {
    let dir = tempdir().unwrap();
    let (app, seen) = capture_upload();
    let node = publish(&dir, "batch.test", &app, None);
    let mut client = tcp(node.port);
    let head =
        "POST / HTTP/1.1\r\nHost: batch.test\r\nTransfer-Encoding: chunked\r\nTrailer: x-end\r\n";
    for expect in [false, true] {
        *seen.lock().unwrap() = Capture::default();
        if expect {
            client
                .write_all(format!("{head}Expect: 100-continue\r\n\r\n").as_bytes())
                .unwrap();
            assert_eq!(read_head(&mut client), "HTTP/1.1 100 Continue\r\n\r\n");
            client.write_all(b"1\r\na\r\n").unwrap();
        } else {
            client
                .write_all(format!("{head}\r\n1\r\na\r\n").as_bytes())
                .unwrap();
        }
        wait(2, || seen.lock().unwrap().chunks == [b"a".as_slice()]);
        client.write_all(b"5\r\n01234\r\n4\r\nmany\r\n").unwrap();
        wait(2, || seen.lock().unwrap().chunks.concat() == b"a01234many");
        if !expect {
            assert_eq!(seen.lock().unwrap().chunks, [b"a".as_slice(), b"01234many"]);
        }
        let mut tail = b"1\r\nz\r\n".repeat(65);
        tail.extend_from_slice(b"4000\r\n");
        tail.extend([b'x'; 16384]);
        tail.extend_from_slice(b"\r\n0\r\nx-end: done\r\nx-other: drop\r\n\r\n");
        client.write_all(&tail).unwrap();
        let response = read_response(&mut client);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"ok");
        let capture = seen.lock().unwrap();
        assert_eq!(
            capture.chunks.concat(),
            [b"a01234many".as_slice(), &[b'z'; 65], &[b'x'; 16384]].concat()
        );
        assert_eq!(capture.trailers, [("x-end".to_owned(), "done".to_owned())]);
    }
    assert_eq!(node.cli(&["status"])["metrics"]["attempts"], 2);
}

#[test]
fn test_tls_chunked_ready() {
    let dir = tempdir().unwrap();
    let ca = Ca::new(dir.path());
    let app = Server::new(|socket| {
        let mut reader = BufReader::new(socket);
        loop {
            let head = read_head(&mut reader);
            if head.is_empty() {
                break;
            }
            assert_eq!(chunked_method(&head), "POST");
            let body = read_body(&head, &mut reader);
            ok(reader.get_mut(), hash(&SHA256, &body).as_ref());
        }
    });
    let node = publish(&dir, "chunks.test", &app, Some(&ca));
    let mut client = node.connect("chunks.test", false).unwrap();
    for size in [8191, 8192, 8193, 16383, 16384, 16385, 65536] {
        let data = pattern(size);
        client
            .write_all(
                b"POST / HTTP/1.1\r\nHost: chunks.test\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .unwrap();
        let mut chunks = b"1\r\na\r\n".repeat(64);
        write!(chunks, "{size:x}\r\n").unwrap();
        chunks.extend_from_slice(&data);
        chunks.extend_from_slice(b"\r\n0\r\n\r\n");
        // Do not wake a stalled reader with another write.
        client.write_all(&chunks).unwrap();
        let response = read_response(&mut client);
        assert_eq!(response.status, 200);
        let expected = [b"a".repeat(64), data].concat();
        assert_eq!(response.body, hash(&SHA256, &expected).as_ref());
    }
}

#[test]
fn test_streamed_get_and_head() {
    let dir = tempdir().unwrap();
    let (tx, rx) = mpsc::channel();
    let app = Server::new(move |mut sock| {
        loop {
            let head = read_head(&mut sock);
            if head.is_empty() {
                break;
            }
            let method = chunked_method(&head);
            let mut chunk = [0; b"5\r\nhello\r\n0\r\n\r\n".len()];
            sock.read_exact(&mut chunk).unwrap();
            tx.send((method.to_string(), chunk)).unwrap();
            ok(&mut sock, b"");
        }
    });
    let node = publish(&dir, "body.test", &app, None);
    for method in ["GET", "HEAD"] {
        let response = wire(
            node.port,
            format!(
                "{method} / HTTP/1.1\r\nHost: body.test\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
            ),
        );
        assert!(response.starts_with(b"HTTP/1.1 200"));
        let (observed, chunk) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(observed, method);
        assert_eq!(&chunk, b"5\r\nhello\r\n0\r\n\r\n");
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn test_early_response_retires_upload() {
    let dir = tempdir().unwrap();
    let (resume, rx) = mpsc::channel();
    let rx = Mutex::new(rx);
    let (extra, observed) = mpsc::channel();
    let app = Server::new(move |mut sock| {
        let head = read_head(&mut sock);
        if head.starts_with("GET ") {
            ok(&mut sock, b"ok");
            return;
        }
        let tail = pattern(1 << 20);
        write!(
            sock,
            "HTTP/1.1 413 Content Too Large\r\nContent-Length: {}\r\n\r\nx",
            tail.len() + 1
        )
        .unwrap();
        rx.lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(4))
            .unwrap();
        sock.write_all(&tail).unwrap();
        extra.send(sock.read(&mut [0]).unwrap()).unwrap();
    });
    let node = publish(&dir, "early.test", &app, None);
    let mut client = tcp(node.port);
    client.write_all(b"POST / HTTP/1.1\r\nHost: early.test\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n").unwrap();
    let head = read_head(&mut client);
    assert!(head.starts_with("HTTP/1.1 413 "));
    let mut prefix = [0];
    client.read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, [b'x']);
    client.write_all(b"y").unwrap();
    resume.send(()).unwrap();
    let mut received = vec![0; 1 << 20];
    client.read_exact(&mut received).unwrap();
    assert_eq!(received, pattern(1 << 20));
    assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), 0);
    assert_eq!(client.read(&mut prefix).unwrap(), 0);
    let response = node.get("early.test", "/");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ok");
    let status = node.cli(&["status"]);
    assert_eq!(status["metrics"]["attempts"], 2);
    assert_eq!(status["metrics"]["dials"], 2);
}

#[cfg(target_os = "linux")]
#[test]
fn test_client_close_during_origin_wait_and_discard() {
    let dir = tempdir().unwrap();
    let (accepted, incoming) = mpsc::channel();
    let (closed, complete) = mpsc::channel();
    let app = Server::new(move |mut sock| {
        let head = read_head(&mut sock);
        if head.starts_with("GET /discard ") {
            sock.write_all(b"HTTP/1.1 413 Content Too Large\r\nContent-Length: 5\r\n\r\nearly")
                .unwrap();
        }
        accepted.send(()).unwrap();
        assert_eq!(sock.read(&mut [0]).unwrap(), 0);
        closed.send(()).unwrap();
    });
    let node = publish(&dir, "cancel.test", &app, None);
    let pid = node.child.as_ref().unwrap().id();
    let count = || {
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap()
            .count()
    };
    let baseline = count();
    for path in ["/discard", "/wait"].into_iter().cycle().take(20) {
        let body = if path == "/discard" {
            "Content-Length: 50\r\n"
        } else {
            ""
        };
        let mut client = tcp(node.port);
        write!(
            client,
            "GET {path} HTTP/1.1\r\nHost: cancel.test\r\n{body}\r\n"
        )
        .unwrap();
        incoming.recv_timeout(Duration::from_secs(2)).unwrap();
        if path == "/discard" {
            assert!(read_head(&mut client).starts_with("HTTP/1.1 413 "));
        }
        drop(client);
        complete.recv_timeout(Duration::from_secs(2)).unwrap();
        wait(2, || count() <= baseline);
    }
    let state = node.cli(&["status", "--host", "cancel.test"]);
    let target = &state["sites"][0]["upstreams"]["/"][0];
    assert_eq!(target["active"], 0);
    assert_eq!(target["failures"], 0);
}

#[cfg(target_os = "linux")]
#[test]
fn test_paused_reader() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let dir = tempdir().unwrap();
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let app = Server::new(move |mut sock| {
        read_head(&mut sock);
        write!(
            sock,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            64 << 20
        )
        .unwrap();
        let chunk = [b'a'; 16384];
        for _ in 0..4096 {
            if sock.write_all(&chunk).is_err() {
                break;
            }
            count.fetch_add(chunk.len(), Relaxed);
        }
    });
    let node = publish(&dir, "bulk.test", &app, None);
    let pid = node.child.as_ref().unwrap().id();
    let resident = || {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/statm")).unwrap();
        stat.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<usize>()
            .unwrap()
            * rustix::param::page_size()
    };
    let base = resident();
    let mut client = tcp(node.port);
    socket2::SockRef::from(&client)
        .set_recv_buffer_size(32768)
        .unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: bulk.test\r\n\r\n")
        .unwrap();
    client.read_exact(&mut [0]).unwrap();
    wait(12, || sent.load(Relaxed) > 65536);
    thread::sleep(Duration::from_millis(400));
    assert!(sent.load(Relaxed) < 16 << 20);
    assert!(resident() < base + (8 << 20));
    assert_eq!(node.cli(&["status"])["metrics"]["active"], 1);
    drop(client);
    wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
    assert_eq!(node.cli(&["status"])["metrics"]["aborted"], 1);
}

#[test]
fn test_paused_tls_upload() {
    let dir = tempdir().unwrap();
    let ca = Ca::new(dir.path());
    let (first, observed) = mpsc::channel();
    let app = Server::new(move |mut sock| {
        let head = read_head(&mut sock);
        let (_, _, headers) = parse_request(&head);
        let size = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .unwrap()
            .1
            .parse::<usize>()
            .unwrap();
        let mut body = vec![0; size];
        sock.read_exact(&mut body[..1024]).unwrap();
        first.send(()).unwrap();
        sock.read_exact(&mut body[1024..]).unwrap();
        ok(&mut sock, hash(&SHA256, &body).as_ref());
    });
    let node = publish(&dir, "upload.test", &app, Some(&ca));
    let body = pattern(2 << 20);
    let mut client = node.connect("upload.test", false).unwrap();
    let mut head = format!(
        "POST / HTTP/1.1\r\nHost: upload.test\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    head.extend_from_slice(&body[..4096]);
    client.write_all(&head).unwrap();
    observed.recv_timeout(Duration::from_secs(3)).unwrap();
    #[cfg(target_os = "linux")]
    {
        let pid = node.child.as_ref().unwrap().id();
        let cpu = || {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let ticks = stat
                .split_whitespace()
                .skip(13)
                .take(2)
                .map(|s| s.parse::<u64>().unwrap())
                .sum::<u64>();
            ticks as f64 / rustix::param::clock_ticks_per_second() as f64
        };
        let start = cpu();
        thread::sleep(Duration::from_millis(500));
        assert!(cpu() - start < 0.2);
    }
    assert_eq!(node.cli(&["status"])["metrics"]["active"], 1);
    client.write_all(&body[4096..]).unwrap();
    let response = read_response(&mut client);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, hash(&SHA256, &body).as_ref());
    wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
}

#[test]
fn origin_read_timeout() {
    let dir = tempdir().unwrap();
    let app = Server::new(|mut sock| {
        let head = read_head(&mut sock);
        let (_, path, _) = parse_request(&head);
        if path == "/stream" {
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\none")
                .unwrap();
            for byte in b"234" {
                thread::sleep(Duration::from_millis(120));
                sock.write_all(&[*byte]).unwrap();
            }
        } else if matches!(path, "/slow" | "/default") {
            thread::sleep(Duration::from_millis(500));
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            return;
        }
        let _ = sock.read(&mut [0]);
    });
    let host = "deadline.test";
    let mut node = publish(&dir, host, &app, None);
    node.apply(&node.plan(host, &app.url, &["--read-timeout-ms", "300"]));
    node.apply(&node.plan(
        host,
        &app.url,
        &["--prefix", "/slow", "--read-timeout-ms", "1200"],
    ));
    node.stop();
    node.start();
    assert_eq!(node.get(host, "/silent").status, 504);
    let started = std::time::Instant::now();
    let reply = wire(
        node.port,
        format!("GET /stream HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
    );
    assert!(reply.starts_with(b"HTTP/1.1 200 "));
    assert!(reply.ends_with(b"\r\n\r\none234"));
    assert!(started.elapsed() < Duration::from_secs(2));
    wait(3, || node.cli(&["status"])["metrics"]["truncated"] == 1);
    assert_eq!(node.get(host, "/slow").body, b"ok");
    let revision = node.cli(&["status"])["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    node.apply(&node.plan(host, &app.url, &["--read-timeout-ms", "0"]));
    assert_eq!(node.get(host, "/default").body, b"ok");
    let plan = node.cli(&["plan", "--rollback-to", &revision]);
    node.apply(plan["plan_id"].as_str().unwrap());
    assert_eq!(node.get(host, "/default").status, 504);
    node.expect(
        &["plan", "--host", host, "--read-timeout-ms", "3600001"],
        "invalid_input",
    );
}

#[test]
fn truncated_reply_keeps_final_headers() {
    let dir = tempdir().unwrap();
    let app = Server::new(|mut sock| {
        let head = read_head(&mut sock);
        let (_, path, _) = parse_request(&head);
        let mut out = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n".to_vec();
        if path == "/partial" {
            out.extend_from_slice(b"first");
        }
        sock.write_all(&out).unwrap();
    });
    let mut node = Node::new(dir.path(), "state", &["--http10", "--max-fails", "0"], None);
    node.start();
    let host = "incomplete.test";
    node.apply(&node.plan(host, &app.url, &["--https", "local"]));
    for version in ["1.0", "1.1"] {
        for (path, expected) in [("/empty", ""), ("/partial", "first")] {
            let reply = wire(
                node.port,
                format!("GET {path} HTTP/{version}\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
            );
            assert!(
                reply.starts_with(format!("HTTP/{version} 200 ").as_bytes()),
                "{version} {path} {reply:?}"
            );
            let (head, body) = std::str::from_utf8(&reply)
                .unwrap()
                .split_once("\r\n\r\n")
                .unwrap();
            assert!(
                head.to_ascii_lowercase()
                    .contains("\r\ncontent-length: 100")
            );
            assert_eq!(body, expected);
        }
    }
    wait(3, || node.cli(&["status"])["metrics"]["truncated"] == 4);
}

#[test]
fn route_path_and_chunked_delivery() {
    let dir = tempdir().unwrap();
    let app = Server::new(|mut sock| {
        let head = read_head(&mut sock);
        let (method, path, _) = parse_request(&head);
        let status = if path == "/cached" {
            "304 Not Modified"
        } else {
            "200 OK"
        };
        let len = if path == "/cut" { 50 } else { path.len() };
        write!(
            sock,
            "HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        if method != "HEAD" && path != "/cached" {
            sock.write_all(path.as_bytes()).unwrap();
        }
    });
    let host = "path.test";
    let mut node = Node::new(dir.path(), "state", &["--http10"], None);
    node.start();
    node.apply(&node.plan(host, &app.url, &["--https", "local"]));
    node.apply(&node.plan(
        host,
        &app.url,
        &[
            "--prefix",
            "/app",
            "--strip-prefix",
            "true",
            "--chunked-response",
            "true",
        ],
    ));
    node.expect(
        &["plan", "--host", host, "--strip-prefix", "true"],
        "invalid_input",
    );
    node.stop();
    node.start();
    for (path, expected) in [
        ("/app", "/"),
        ("/app?x=1", "/?x=1"),
        ("/app/a%2Fb?x=a%2Bb", "/a%2Fb?x=a%2Bb"),
        ("/app//next", "/next"),
        ("/app///next", "/next"),
        ("/app//other.test/x", "/other.test/x"),
        ("/app//", "/"),
        ("/app///?a=//", "/?a=//"),
        ("/app/../a//b?x=//", "/../a//b?x=//"),
        ("/app/%2e%2e/%2Fx", "/%2e%2e/%2Fx"),
        ("/apple", "/apple"),
        ("/app%2Fa", "/app%2Fa"),
    ] {
        assert_eq!(node.get(host, path).body, expected.as_bytes());
    }
    let raw = |method: &str, version: &str, path: &str| {
        let packet =
            format!("{method} {path} HTTP/{version}\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        String::from_utf8(wire(node.port, packet))
            .unwrap()
            .to_ascii_lowercase()
    };
    for (method, version, path) in [
        ("GET", "1.0", "/app"),
        ("HEAD", "1.1", "/app"),
        ("GET", "1.1", "/app/cached"),
    ] {
        let response = raw(method, version, path);
        assert!(!response.contains("transfer-encoding:"));
        if path == "/app/cached" {
            // Hyper omits the optional representation length on a 304.
            assert!(response.starts_with("http/1.1 304 "));
            assert!(!response.contains("content-length:"));
        } else {
            assert!(response.starts_with(&format!("http/{version} 200 ")));
            assert!(
                response.contains("\r\ncontent-length: 1\r\n"),
                "{response:?}"
            );
        }
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, if version == "1.0" { "/" } else { "" });
    }
    for (path, tail) in [
        ("/app/ok", "3\r\n/ok\r\n0\r\n\r\n"),
        ("/app/cut", "4\r\n/cut\r\n"),
    ] {
        let response = raw("GET", "1.1", path);
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(head.contains("transfer-encoding: chunked") && !head.contains("content-length:"));
        assert_eq!(body, tail);
    }
    node.apply(&node.plan(
        host,
        &app.url,
        &[
            "--prefix",
            "/app",
            "--strip-prefix",
            "false",
            "--chunked-response",
            "false",
        ],
    ));
    let restored = node.get(host, "/app/ok");
    assert_eq!(restored.header("content-length"), Some("7"));
    assert_eq!(restored.body, b"/app/ok");
    assert_eq!(node.get(host, "/app//ok").body, b"/app//ok");
}

#[test]
fn strip_prefix_nested_and_error_page() {
    let dir = tempdir().unwrap();
    let app = Server::new(|mut sock| {
        let head = read_head(&mut sock);
        let (_, path, fields) = parse_request(&head);
        assert!(
            fields
                .iter()
                .any(|(name, value)| name == "host" && value == "nested.test")
        );
        if path == "/fail" {
            sock.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        } else {
            ok(&mut sock, path.as_bytes());
        }
    });
    let mut node = Node::new(dir.path(), "state", &[], None);
    node.start();
    node.load(json!([{"host":"nested.test","https":"local","routes":[
        {"prefix":"/api", "strip_prefix":true, "upstreams":[app.url]},
        {"prefix":"/api/v1", "strip_prefix":true, "upstreams":[app.url],
         "error_page":{"kind":"fetch","status":502,"path":"/api/v1/notice"}}
    ]}]));
    for (path, expected) in [
        ("/api/v1", "/"),
        ("/api/v1//x//y", "/x//y"),
        ("/api/v10//x", "/v10//x"),
        ("/api/v1//fail", "/api/v1/notice"),
    ] {
        assert_eq!(
            node.get("nested.test", path).body,
            expected.as_bytes(),
            "{path}"
        );
    }
}

#[test]
fn surplus_origin_data_retires_socket() {
    let dir = tempdir().unwrap();
    let (tx, closed) = mpsc::channel();
    let app = Server::new(move |mut sock| {
        let head = read_head(&mut sock);
        let (_, path, _) = parse_request(&head);
        let payload: &[u8] = match path {
            "/chunks" => b"Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\nsurplus",
            "/length" => b"Content-Length: 3\r\n\r\nabcsurplus",
            "/zero" => b"Content-Length: 0\r\n\r\nsurplus",
            "/ok" => return ok(&mut sock, b"next"),
            _ => panic!("unexpected path {path}"),
        };
        let mut response = b"HTTP/1.1 200 OK\r\n".to_vec();
        response.extend_from_slice(payload);
        sock.write_all(&response).unwrap();
        tx.send(sock.read(&mut [0])).unwrap();
    });
    let node = publish(&dir, "boundary.test", &app, None);
    let mut client = BufReader::new(tcp(node.port));
    for path in ["/chunks", "/length", "/zero"] {
        write!(
            client.get_mut(),
            "GET {path} HTTP/1.1\r\nHost: boundary.test\r\n\r\n"
        )
        .unwrap();
        let reply = read_response(&mut client);
        assert_eq!(reply.status, 200);
        assert_eq!(
            reply.body,
            if path == "/zero" {
                &b""[..]
            } else {
                &b"abc"[..]
            }
        );
        assert_eq!(
            closed
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap(),
            0
        );
    }
    client
        .get_mut()
        .write_all(b"GET /ok HTTP/1.1\r\nHost: boundary.test\r\nConnection: close\r\n\r\n")
        .unwrap();
    assert_eq!(read_response(&mut client).body, b"next");
}

#[test]
fn test_origin_framing() {
    let dir = tempdir().unwrap();
    let app = Server::new(|mut sock| {
        loop {
            let head = read_head(&mut sock);
            if head.is_empty() {
                break;
            }
            let (method, path, fields) = parse_request(&head);
            match (method, path) {
                ("HEAD", _) => sock.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap(),
                ("GET", "/created") => sock.write_all(
                    b"HTTP/1.1 201 Created\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nnew\r\n2\r\n42\r\n0\r\n\r\n"
                ).unwrap(),
                ("GET", "/cached") => sock.write_all(
                    b"HTTP/1.1 304 Not Modified\r\nCache-Control: private\r\n\
                      Expires: Wed, 21 Oct 2015 07:28:00 GMT\r\nContent-Length: 320\r\n\r\n"
                ).unwrap(),
                ("GET", "/relative") => sock.write_all(
                    b"HTTP/1.1 301 Moved Permanently\r\nContent-Length: 5\r\nLocation: ../new?p=1\r\n\r\nmoved"
                ).unwrap(),
                ("GET", "/split") => {
                    for part in ["HTTP/1.", "1 200 OK\r\nContent-Le", "ngth: 2\r\n\r\nok"] {
                        sock.write_all(part.as_bytes()).unwrap();
                        thread::sleep(Duration::from_millis(30));
                    }
                }
                ("GET", path) => ok(&mut sock, &vec![b'x'; path[1..].parse().unwrap()]),
                ("POST" | "PUT", _) => {
                    let length = fields.iter().find(|(name, _)| name == "content-length")
                        .map_or("0", |(_,v)| v.as_str());
                    ok(&mut sock, format!("{method}:{length}").as_bytes());
                }
                _ => panic!("unexpected request: {head}"),
            }
        }
    });
    let node = publish(&dir, "response.test", &app, None);
    let mut client = BufReader::new(tcp(node.port));
    // Check all responses on the same socket so any spurious body bytes
    // interfere with the next status line.
    for (method, path, status, body) in [
        ("HEAD", "/", 200, vec![]),
        ("GET", "/created", 201, b"new42".to_vec()),
        ("GET", "/cached", 304, vec![]),
        ("GET", "/0", 200, vec![]),
        ("POST", "/", 200, b"POST:0".to_vec()),
        ("PUT", "/", 200, b"PUT:0".to_vec()),
        ("GET", "/relative", 301, b"moved".to_vec()),
        ("GET", "/split", 200, b"ok".to_vec()),
        ("GET", "/499", 200, vec![b'x'; 499]),
        ("GET", "/500", 200, vec![b'x'; 500]),
        ("GET", "/501", 200, vec![b'x'; 501]),
    ] {
        let length = if matches!(method, "POST" | "PUT") {
            "Content-Length: 0\r\n"
        } else {
            ""
        };
        write!(
            client.get_mut(),
            "{method} {path} HTTP/1.1\r\nHost: response.test\r\n{length}\r\n"
        )
        .unwrap();
        if method == "HEAD" {
            let head = read_head(&mut client);
            assert!(head.starts_with("HTTP/1.1 200 "));
            assert!(!head.to_ascii_lowercase().contains("transfer-encoding:"));
            continue;
        }
        let response = read_response(&mut client);
        assert_eq!(response.status, status, "{method} {path}");
        assert_eq!(response.body, body, "{method} {path}");
        if status == 304 {
            assert_eq!(response.header("cache-control"), Some("private"));
            assert_eq!(
                response.header("expires"),
                Some("Wed, 21 Oct 2015 07:28:00 GMT")
            );
        } else if status == 301 {
            assert_eq!(response.header("location"), Some("../new?p=1"));
        }
    }
    for (method, path) in [("HEAD", "/"), ("GET", "/cached")] {
        let raw = wire(
            node.port,
            format!("{method} {path} HTTP/1.1\r\nHost: response.test\r\nConnection: close\r\n\r\n"),
        );
        let (_, body) = std::str::from_utf8(&raw)
            .unwrap()
            .split_once("\r\n\r\n")
            .unwrap();
        assert!(body.is_empty());
    }
}
