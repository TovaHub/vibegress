//! HTTP/2 wire checks through the installed or Cargo-built server.
use super::streaming::capture_upload;
use crate::support::*;
use openssl::x509::X509;
use std::{
    fs,
    io::{self, Read, Write},
    sync::mpsc,
    time::Duration,
};

fn proxy(host: &str, url: &str, args: &[&str]) -> (TempDir, Ca, Node) {
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let mut node = Node::new(root.path(), "state", args, Some(&ca));
    node.start();
    node.apply(&node.plan(host, url, &[]));
    node.ready(host);
    (root, ca, node)
}

#[test]
fn test_h2_and_provided() {
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let mut node = Node::new(root.path(), "state", &[], Some(&ca));
    let a = Origin::new("original");
    let b = Origin::new("other");
    let c = Origin::new("new");
    let host = "h2.test";
    node.start();
    node.apply(&node.plan(host, &a.url, &["--https", "provided"]));
    let directory = node.state.join("provided").join(host);
    fs::create_dir_all(&directory).unwrap();
    let write_chain = |chain: &str| {
        fs::write(directory.join("chain.pem"), chain).unwrap();
        digest(X509::from_pem(chain.as_bytes()).unwrap().to_der().unwrap())
    };
    let (chain, key) = ca.issue(host);
    let fingerprint = write_chain(&chain);
    fs::write(directory.join("key.pem"), key).unwrap();
    wait(12, || node.cert(host)["state"] == "ready");
    assert_eq!(node.ready(host), fingerprint);
    let mut client = H2::new(node.connect(host, true).unwrap());
    let fields = [("te", "trailers")];
    assert_eq!(client.get(host, "/", &fields).body, a.body);
    assert_eq!(client.get("other.test", "/", &fields).status, 421);
    let stream = client.begin(host, "/trail", &fields);
    let (response, trailers) = client.finish(stream);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"abc");
    assert!(trailers.contains(&("x-end".into(), "done".into())));

    node.apply(&node.plan(host, &b.url, &[]));
    assert_eq!(client.get(host, "/", &fields).body, b.body);
    // Leave the old key in place and verify a new connection still gets the
    // last working certificate while the replacement chain cannot be served.
    let (chain, key) = ca.issue(host);
    let updated = write_chain(&chain);
    assert_ne!(updated, fingerprint);
    wait(12, || node.cert(host)["state"] == "degraded");
    let check = node.connect(host, false).unwrap();
    assert_eq!(
        digest(&check.conn.peer_certificates().unwrap()[0]),
        fingerprint
    );
    drop(check);
    fs::write(directory.join("key.pem"), key).unwrap();
    wait(12, || node.cert(host)["fingerprint"] == updated);
    assert_eq!(node.ready(host), updated);
    let delete = node.cli(&["plan", "--host", host, "--delete"]);
    node.apply(delete["plan_id"].as_str().unwrap());
    node.apply(&node.plan(host, &c.url, &["--https", "provided"]));
    assert_eq!(client.get(host, "/", &fields).status, 421);
    assert!(ca.lock().attempts.is_empty());
}

#[test]
fn test_h2_live_drain() {
    let a = Origin::new("original");
    let c = Origin::new("new");
    let host = "drain.test";
    let (_root, _ca, mut node) = proxy(host, &a.url, &["--drain-seconds", "3"]);
    let mut client = H2::new(node.connect(host, true).unwrap());
    let original = client.begin(host, "/stream", &[]);
    assert_eq!(client.read_data(original), b"data: 1\n\n");
    assert_eq!(client.limit, 32);
    node.apply(&node.plan(host, &c.url, &[]));
    assert_eq!(client.get(host, "/", &[]).body, c.body);

    node.terminate();
    wait(2, || !node.state.join("admin.sock").exists());
    let contender = output(
        node.cmd()
            .args(["serve", "--http", &format!("127.0.0.1:{}", port())]),
        2,
    );
    assert!(!contender.status.success());
    assert!(String::from_utf8_lossy(&contender.stderr).contains("state already in use"));
    a.resume();
    // GOAWAY permits the already accepted stream to finish with END_STREAM.
    assert_eq!(client.finish(original).0.body, a.body);
    assert!(finish(&mut node.child.take().unwrap(), 6).success());
}

#[test]
fn test_h2_capacity_and_reset() {
    let app = Origin::new("original");
    let host = "capacity.test";
    let (_root, _ca, node) = proxy(host, &app.url, &[]);
    let mut client = H2::new(node.connect(host, true).unwrap());
    assert_eq!(client.limit, 32);
    let streams: Vec<_> = (0..32)
        .map(|_| client.begin(host, "/stream", &[]))
        .collect();
    assert_eq!(client.open("GET", host, "/stream", &[], true), None);
    let active = || {
        node.cli(&["status", "--host", host])["sites"][0]["upstreams"]["/"][0]["active"]
            .as_u64()
            .unwrap()
    };
    wait(12, || active() == 32);
    for stream in streams {
        client.cancel(stream);
    }
    wait(12, || active() == 0);
    app.resume();
    assert_eq!(node.https(host, "/").body, app.body);
}

#[test]
fn test_method_policy() {
    let (sender, seen) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        while let Ok(1) = socket.peek(&mut [0]) {
            let head = read_head(&mut socket);
            let method = head.split_ascii_whitespace().next().unwrap();
            sender.send(method.to_owned()).unwrap();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{method}",
                method.len()
            )
            .unwrap();
        }
    });
    let host = "methods.test";
    let (_root, _ca, mut node) = proxy(host, &app.url, &[]);
    node.apply(&node.plan("other.test", &app.url, &["--https", "local"]));
    wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
    let before = node.cli(&["status"]);
    let other = |port| {
        let mut socket = tcp(port);
        socket
            .write_all(b"foo / HTTP/1.1\r\nHost: other.test\r\n\r\n")
            .unwrap();
        let response = read_response(&mut socket);
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"foo");
    };
    other(node.port);
    let mut client = H2::new(node.connect(host, true).unwrap());
    let exchange = |client: &mut H2, method: &str| {
        let id = client.open(method, host, "/", &[], true).unwrap();
        let response = client.finish(id).0;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, method.as_bytes());
    };
    exchange(&mut client, "foo");
    let plan = node.cli(&[
        "plan",
        "--host",
        host,
        "--method-policy",
        "uppercase-or-close",
    ]);
    assert_eq!(plan["after"].as_array().unwrap().len(), 1);
    assert_eq!(plan["after"][0]["host"], host);
    assert_eq!(plan["after"][0]["method_policy"], "uppercase_or_close");
    node.apply(plan["plan_id"].as_str().unwrap());
    let reset = client.open("foo", host, "/", &[], true).unwrap();
    client.expect_reset(reset);
    exchange(&mut client, "A_B");
    exchange(&mut client, "GET");
    drop(client);

    node.stop();
    node.start();
    node.ready(host);
    let mut tls = node.connect(host, false).unwrap();
    let lowercase = b"foo / HTTP/1.1\r\nHost: methods.test\r\n\r\n";
    tls.write_all(lowercase).unwrap();
    // The peer may close TCP before sending TLS close_notify.
    match tls.read(&mut [0; 1]) {
        Ok(0) => (),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => (),
        result => panic!("expected close without response, got {result:?}"),
    }
    other(node.port);
    assert_eq!(
        seen.try_iter().collect::<Vec<_>>(),
        ["foo", "foo", "A_B", "GET", "foo"]
    );
    let rollback = node.cli(&[
        "plan",
        "--rollback-to",
        before["revision"].as_str().unwrap(),
    ]);
    node.apply(rollback["plan_id"].as_str().unwrap());
    let mut tls = node.connect(host, false).unwrap();
    tls.write_all(lowercase).unwrap();
    let response = read_response(&mut tls);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"foo");
    assert_eq!(
        node.cli(&["status", "--host", host])["sites"][0]["method_policy"],
        "token"
    );
}

#[test]
fn test_h2_length_reset_isolated() {
    let (sender, seen) = mpsc::channel();
    let app = Server::new(move |mut socket| {
        let head = read_head(&mut socket);
        if head.starts_with("GET ") {
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nhealthy")
                .unwrap();
            return;
        }
        assert!(head.starts_with("POST "));
        let size = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("x-first"))
            .unwrap()
            .1
            .trim()
            .parse()
            .unwrap();
        let mut data = vec![0; size];
        socket.read_exact(&mut data).unwrap();
        sender.send(data).unwrap();
        let mut tail = [0; 1];
        let read = socket.read(&mut tail).unwrap();
        sender.send(tail[..read].to_vec()).unwrap();
    });
    let host = "length.test";
    let (_root, _ca, node) = proxy(host, &app.url, &[]);
    let mut client = H2::new(node.connect(host, true).unwrap());
    for (id, prefix, tail) in [(1, "0123456789", "many"), (3, "0123", "56789")] {
        let first = prefix.len().to_string();
        let fields = [("content-length", "10"), ("x-first", first.as_str())];
        assert_eq!(client.open("POST", host, "/", &fields, false), Some(id));
        client.data(id, &[prefix.as_bytes()], false);
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(12)).unwrap(),
            prefix.as_bytes()
        );
        client.data(id, &[tail.as_bytes()], true);
        assert_eq!(client.expect_reset(id), 1, "expected PROTOCOL_ERROR");
        assert!(
            seen.recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_empty()
        );
    }
    let id = client.begin(host, "/", &[]);
    assert_eq!(id, 5);
    assert_eq!(client.finish(id).0.body, b"healthy");
    wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
}

#[test]
fn test_h2_upload_batches() {
    let (app, capture) = capture_upload();
    let host = "batch.test";
    let (_root, _ca, node) = proxy(host, &app.url, &[]);
    let mut client = H2::new(node.connect(host, true).unwrap());
    let id = client
        .open("POST", host, "/", &[("trailer", "x-end")], false)
        .unwrap();
    let mut expected: Vec<u8> = (0..64).collect();
    client.data(id, &expected.chunks(1).collect::<Vec<_>>(), false);
    wait(12, || capture.lock().unwrap().chunks.concat() == expected);
    let first = capture.lock().unwrap().chunks.len();
    assert!(first < expected.len());
    let tail = [b'x'; 16384];
    client.data(id, &[&tail, b"y", b"z"], false);
    client.trailers(id, &[("x-end", "done"), ("x-other", "drop")]);
    assert_eq!(client.finish(id).0.status, 200);
    expected.extend(tail);
    expected.extend_from_slice(b"yz");
    let capture = capture.lock().unwrap();
    assert_eq!(capture.chunks.concat(), expected);
    assert_eq!(capture.trailers, [("x-end".to_owned(), "done".to_owned())]);
}
