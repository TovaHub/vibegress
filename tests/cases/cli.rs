use crate::support::*;
use std::{
    fs,
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::Barrier,
    thread,
    time::Duration,
};

// Send raw frames so duplicate fields and a lost reply cross the real control socket.
fn submit(node: &Node, raw: &[u8]) -> UnixStream {
    let mut socket = UnixStream::connect(node.state.join("admin.sock")).unwrap();
    let timeout = Some(Duration::from_secs(2));
    socket.set_read_timeout(timeout).unwrap();
    socket.set_write_timeout(timeout).unwrap();
    socket.write_all(&(raw.len() as u32).to_be_bytes()).unwrap();
    socket.write_all(raw).unwrap();
    socket
}

fn reject_start(node: &Node) {
    let attempt = output(node.cmd().args(&node.args), 3);
    assert_eq!(attempt.status.code(), Some(1), "{attempt:?}");
}

#[test]
fn test_cli_recovery() {
    let root = tempdir().unwrap();
    let a = Origin::new("original");
    let b = Origin::new("other");
    let mut node = Node::new(root.path(), "state", &["--plan-seconds", "2"], None);
    node.start();
    let local = ["--https", "local"];
    let first = node.plan("A.test.", &a.url, &local);
    let second = node.plan("b.test", &b.url, &local);
    let go = Barrier::new(2);
    let apply = |id: &str| {
        go.wait();
        node.run(&["apply", "--plan", id])
    };
    let results = thread::scope(|s| {
        let racing = s.spawn(|| apply(&first));
        let other = apply(&second);
        [racing.join().unwrap(), other]
    });
    let mut codes = results
        .each_ref()
        .map(|value| value["code"].as_str().unwrap());
    codes.sort_unstable();
    assert_eq!(codes, ["ok", "stale_plan"]);
    node.apply(&node.plan("a.test", &a.url, &local));
    assert_eq!(node.apply(&node.plan("a.test", &a.url, &[]))["noop"], true);
    let status = node.cli(&["status"]);
    let revision = status["revision"].as_str().unwrap();

    let file = root.path().join("bad.json");
    for data in [
        r#"{"schema_version":1,"schema_version":2,"sites":[]}"#,
        r#"{"schema_version":1,"sites":[],"oops":1}"#,
    ] {
        fs::write(&file, data).unwrap();
        node.expect(&["plan", "--file", file.to_str().unwrap()], "invalid_input");
    }
    for url in [
        "http://a:b@127.0.0.1",
        "http://a.test:70000",
        "http://b.test/path",
        "http://192.0.2.1",
        &format!("http://127.0.0.1:{}", node.port),
    ] {
        node.expect(
            &["plan", "--host", "a.test", "--upstream", url],
            "invalid_input",
        );
    }
    for (raw, code) in [
        (
            r#"{"version":1,"version":1,"request_id":"a","command":{"status":{}}}"#,
            "invalid_input",
        ),
        (
            r#"{"version":2,"request_id":"a","command":{"status":{}}}"#,
            "bad_protocol",
        ),
    ] {
        let mut socket = submit(&node, raw.as_bytes());
        let mut len = [0; 4];
        socket.read_exact(&mut len).unwrap();
        let len = u32::from_be_bytes(len) as usize;
        assert!(len <= 1_048_576);
        let mut bytes = vec![0; len];
        socket.read_exact(&mut bytes).unwrap();
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["code"], code);
    }

    reject_start(&node);
    let expired = node.plan("a.test", &b.url, &[]);
    thread::sleep(Duration::from_millis(2100));
    node.expect(&["apply", "--plan", &expired], "expired_plan");
    assert_eq!(node.cli(&["status"])["revision"], revision);

    node.stop();
    let backup = root.path().join("backup");
    copy_tree(&node.state, &backup);
    let head = node.state.join("head");
    fs::remove_file(&head).unwrap();
    reject_start(&node);
    fs::copy(backup.join("head"), &head).unwrap();
    fs::write(node.state.join(revision), b"{}").unwrap();
    reject_start(&node);
    fs::remove_dir_all(&node.state).unwrap();
    copy_tree(&backup, &node.state);
    node.start();
    assert_eq!(node.get("a.test", "/").body, b"original");
    node.stop();
}

#[test]
fn test_socket_reuse_and_receipts() {
    let root = tempdir().unwrap();
    let original = Origin::new("original");
    let other = Origin::new("other");
    let new = Origin::new("new");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "a.test";
    let local = ["--https", "local"];
    node.apply(&node.plan(host, &original.url, &local));
    {
        let mut client = tcp(node.port);
        let mut issue = || {
            write!(client, "GET / HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let response = read_response(&mut client);
            (response.status, response.body)
        };
        assert_eq!(issue(), (200, b"original".to_vec()));
        node.apply(&node.plan(host, &other.url, &[]));
        assert_eq!(issue(), (200, b"other".to_vec()));
        let deletion = node.cli(&["plan", "--host", host, "--delete"]);
        node.apply(deletion["plan_id"].as_str().unwrap());
        node.apply(&node.plan(host, &new.url, &local));
        assert_eq!(issue().0, 421);
    }
    assert_eq!(node.get(host, "/").body, b"new");

    let plan = node.plan(host, &other.url, &[]);
    let raw =
        json!({"version": 1, "request_id": "disconnect", "command": {"apply": {"plan": plan}}});
    let socket = submit(&node, raw.to_string().as_bytes());
    // Keep the peer alive for UID verification, then discard the reply after observing publication.
    socket.shutdown(Shutdown::Write).unwrap();
    wait(12, || node.get(host, "/").body == b"other");
    drop(socket);
    node.kill();
    node.start();
    assert_eq!(node.apply(&plan)["replayed"], true);
    assert_eq!(node.get(host, "/").body, b"other");
    node.stop();
}

#[test]
fn test_telemetry_and_retention() {
    let root = tempdir().unwrap();
    let original = Origin::new("original");
    let other = Origin::new("other");
    let new = Origin::new("new");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "logs.test";
    node.apply(&node.plan(host, &original.url, &["--https", "local"]));
    assert_eq!(node.get(host, "/ok?test_private_parameter").status, 200);
    let mut client = tcp(node.port);
    write!(
        client,
        "GET /stream HTTP/1.1\r\nHost: {host}\r\nAuthorization: test_private_header\r\n\r\n"
    )
    .unwrap();
    assert!(read_head(&mut client).starts_with("HTTP/1.1 200 "));
    drop(client);
    wait(12, || {
        node.cli(&["status"])["metrics"]["aborted"]
            .as_u64()
            .unwrap()
            > 0
    });
    original.resume();
    for url in [&other.url, &new.url].into_iter().cycle().take(35) {
        node.apply(&node.plan(host, url, &[]));
    }
    assert_eq!(
        node.cli(&["status"])["history"].as_array().unwrap().len(),
        32
    );
    node.stop();
    let log = fs::read_to_string(&node.log).unwrap();
    assert!(log.contains("shutdown"));
    assert!(!log.contains("test_private"));
    node.start();
    assert_eq!(node.get(host, "/").body, b"other");
    node.stop();
}
