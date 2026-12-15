use crate::support::*;
use std::{io::Write, sync::mpsc, thread, time::Duration};

#[test]
fn test_upstream_and_health() {
    let root = tempdir().unwrap();
    let a = Origin::new("original");
    let b = Origin::new("other");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "a.test";
    node.apply(&node.plan(host, &a.url, &["--https", "local", "--upstream", &b.url]));
    for expected in [&a.body, &b.body, &a.body, &b.body] {
        assert_eq!(&node.get(host, "/").body, expected);
    }

    let (offline, endpoint) = offline_origin();
    let bad = format!("http://127.0.0.1:{endpoint}");
    node.apply(&node.plan(
        host,
        &bad,
        &["--upstream", &b.url, "--retry", "connect-once"],
    ));
    let attempts = || {
        node.cli(&["status"])["metrics"]["attempts"]
            .as_u64()
            .unwrap()
    };
    let previous = attempts();
    assert_eq!(node.get(host, "/").body, b.body);
    assert_eq!(attempts(), previous + 2);
    let before = b.seen().len();
    node.apply(&node.plan(host, &a.url, &["--upstream", &b.url]));
    let raw = wire(
        node.port,
        b"POST /lost HTTP/1.1\r\nHost: a.test\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx",
    );
    assert!(raw.starts_with(b"HTTP/1.1 502"));
    assert_eq!(attempts(), previous + 3);
    assert_eq!(b.seen().len(), before);
    assert_eq!(
        a.seen().iter().filter(|(path, _)| path == "/lost").count(),
        1
    );

    node.apply(&node.plan(host, &bad, &["--retry", "off"]));
    for status in [502, 502, 502, 503] {
        assert_eq!(node.get(host, "/").status, status);
    }
    drop(offline);
    let revived = Origin::bind("back", "127.0.0.1", endpoint);
    let cooldown = node.cli(&["status"])["sites"][0]["upstreams"]["/"][0]["cooldown_ms"]
        .as_u64()
        .unwrap();
    assert!(cooldown <= 5000);
    thread::sleep(Duration::from_millis(cooldown + 1));
    let probe = node.get(host, "/");
    assert_eq!(probe.status, 200);
    assert_eq!(probe.body, revived.body);
    assert_eq!(revived.seen().len(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn test_dns() {
    use std::io::Read;
    let root = tempdir().unwrap();
    let dns = Dns::new();
    let a = Origin::new("original");
    let b = Origin::new("other");
    let replacement = Origin::bind("replaced", "127.0.0.2", a.port);
    let address = format!("127.0.0.1:{}", dns.port);
    let mut node = Node::new(root.path(), "state", &["--dns", &address], None);
    node.start();

    let many = format!("http://many.test:{}", a.port);
    dns.records(&["127.0.0.1", "127.0.0.2"], 30);
    node.apply(&node.plan(
        "fair.test",
        &many,
        &["--https", "local", "--upstream", &b.url],
    ));
    let mut counts = [0; 3];
    for _ in 0..40 {
        let response = node.get("fair.test", "/");
        assert_eq!(response.status, 200);
        match response.body.as_slice() {
            b"other" => counts[0] += 1,
            b"original" => counts[1] += 1,
            b"replaced" => counts[2] += 1,
            body => panic!("unexpected origin body {body:?}"),
        }
    }
    assert_eq!(counts, [20, 10, 10]);

    dns.set(Some("127.0.0.1"));
    let host = "dns.test";
    let origin = format!("http://origin.test:{}", a.port);
    node.apply(&node.plan(host, &origin, &["--https", "local"]));
    assert_eq!(node.get(host, "/").body, a.body);
    let mut stream = tcp(node.port);
    stream
        .write_all(b"GET /stream HTTP/1.1\r\nHost: dns.test\r\nConnection: close\r\n\r\n")
        .unwrap();
    assert!(read_head(&mut stream).starts_with("HTTP/1.1 200"));
    let mut prefix = [0; 9];
    stream.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"data: 1\n\n");
    dns.set(Some("127.0.0.2"));
    wait(12, || node.get(host, "/").body == replacement.body);
    let old_hits = a.seen().len();
    for _ in 0..5 {
        assert_eq!(node.get(host, "/").body, replacement.body);
    }
    assert_eq!(a.seen().len(), old_hits);
    a.resume();
    let mut tail = Vec::new();
    stream.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, a.body);

    // A transient lookup failure keeps the prior address only during the grace window.
    dns.set(None);
    wait(12, || {
        node.get(host, "/").body == replacement.body && dns.failed() > 0
    });
    wait(15, || node.get(host, "/").status == 503);
    dns.set(Some("192.0.2.1"));
    wait(12, || {
        node.get(host, "/").status == 503
            && node.cli(&["status", "--host", host])["sites"][0]["upstreams"]["/"][0]["policy_denied"]
                == true
    });
    dns.set(Some("127.0.0.1"));
    wait(12, || node.get(host, "/").body == a.body);
}

#[cfg(target_os = "linux")]
#[test]
fn dns_full_answer() {
    let root = tempdir().unwrap();
    let dns = Dns::new();
    let address = format!("127.0.0.1:{}", dns.port);
    let mut node = Node::new(root.path(), "state", &["--dns", &address], None);
    node.start();
    let first = Origin::new("first");
    let port = first.port;
    let mut peers = vec![first];
    for n in 2..=5 {
        peers.push(Origin::bind(&n.to_string(), &format!("127.0.0.{n}"), port));
    }
    let denied = ["192.0.2.1", "192.0.2.2", "192.0.2.3", "192.0.2.4"];
    let mut last = denied.to_vec();
    last.push("127.0.0.1");
    let mut front = last.clone();
    front.rotate_right(1);
    let mut observed = Vec::new();
    for (host, ips) in [
        ("last.test", last.as_slice()),
        ("first.test", front.as_slice()),
        ("none.test", denied.as_slice()),
    ] {
        dns.records(ips, 30);
        let origin = format!("http://origin.{host}:{port}");
        node.apply(&node.plan(host, &origin, &["--https", "local"]));
        let reply = node.get(host, "/");
        let status = node.cli(&["status", "--host", host]);
        let target = &status["sites"][0]["upstreams"]["/"][0];
        observed.push((
            reply.status,
            target["addresses"].as_u64().unwrap(),
            target["policy_denied"].as_bool().unwrap(),
        ));
    }
    let before = node.cli(&["status"])["metrics"]["dials"].as_u64().unwrap();
    for peer in &peers {
        peer.clear_seen();
    }
    let host = "rotation.test";
    let origin = format!("http://rotate.test:{port}");
    dns.records(
        &[
            "127.0.0.1",
            "127.0.0.2",
            "127.0.0.2",
            "127.0.0.3",
            "127.0.0.4",
            "127.0.0.5",
        ],
        30,
    );
    node.apply(&node.plan(host, &origin, &["--https", "local"]));
    for _ in 0..10 {
        assert_eq!(node.get(host, "/").status, 200);
    }
    let hits: Vec<_> = peers.iter().map(|peer| peer.seen().len()).collect();
    let status = node.cli(&["status", "--host", host]);
    assert_eq!(
        (observed, hits),
        (
            vec![(200, 1, true), (200, 1, true), (503, 0, true)],
            vec![2; 5]
        )
    );
    assert_eq!(before, 2);
    assert_eq!(status["sites"][0]["upstreams"]["/"][0]["addresses"], 5);
    assert_eq!(node.cli(&["status"])["metrics"]["dials"], before + 5);

    // Adding a second configured origin changes the outer rotation only.
    let other = Origin::new("single");
    node.apply(&node.plan(host, &origin, &["--upstream", &other.url]));
    for _ in 0..20 {
        assert_eq!(node.get(host, "/").status, 200);
    }
    assert_eq!(other.seen().len(), 10);
    for peer in &peers {
        assert_eq!(peer.seen().len(), 4);
    }
    assert_eq!(node.cli(&["status"])["metrics"]["dials"], before + 6);
}

#[test]
fn test_concurrent_origin_reuse() {
    const CLIENTS: usize = 8;
    let (arrived, arrivals) = mpsc::channel();
    let app = Server::new(move |mut stream| {
        let peer = stream.peer_addr().unwrap();
        while matches!(stream.peek(&mut [0]), Ok(1)) {
            read_head(&mut stream);
            let (release, ready) = mpsc::channel();
            arrived.send((peer, release)).unwrap();
            ready.recv_timeout(Duration::from_secs(4)).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\ncomplete")
                .unwrap();
        }
    });
    let root = tempdir().unwrap();
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "reuse.test";
    node.apply(&node.plan(host, &app.url, &["--https", "local"]));

    // Hold all requests until every socket has been observed, twice.
    let batch = || {
        let peers = thread::scope(|scope| {
            for _ in 0..CLIENTS {
                scope.spawn(|| {
                    let response = node.get(host, "/");
                    assert_eq!(response.status, 200);
                    assert_eq!(response.body, b"complete");
                });
            }
            let (mut peers, permits): (Vec<_>, Vec<_>) = (0..CLIENTS)
                .map(|_| arrivals.recv_timeout(Duration::from_secs(4)).unwrap())
                .unzip();
            for permit in permits {
                permit.send(()).unwrap();
            }
            peers.sort_unstable();
            peers
        });
        wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
        peers
    };
    let first = batch();
    assert!(first.windows(2).all(|pair| pair[0] != pair[1]));
    assert_eq!(batch(), first);
    let metrics = &node.cli(&["status"])["metrics"];
    assert_eq!(metrics["attempts"], 2 * CLIENTS);
    assert_eq!(metrics["dials"], CLIENTS);
}

#[cfg(target_os = "linux")]
#[test]
fn test_global_idle_capacity() {
    let root = tempdir().unwrap();
    let app = Origin::new("pool");
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let fd = format!("/proc/{}/fd", node.child.as_ref().unwrap().id());
    let count = || std::fs::read_dir(&fd).unwrap().count();
    let sites: Vec<_> = (0..100)
        .map(|i| {
            json!({
                "host": format!("s{i}.test"),
                "https": "local",
                "routes": [
                    {"prefix": "/a", "upstreams": [app.url]},
                    {"prefix": "/b", "upstreams": [app.url], "connect_timeout_ms": 2731}
                ]
            })
        })
        .collect();
    node.load(Value::Array(sites));
    let budget = node.cli(&["status"])["limits"]["idle_sockets"]
        .as_u64()
        .unwrap() as usize;
    let baseline = count();
    for i in 0..100 {
        for path in ["/a", "/b"] {
            let response = node.get(&format!("s{i}.test"), path);
            assert_eq!(response.status, 200);
            assert_eq!(response.body, b"pool");
        }
    }
    wait(3, || count() == baseline + budget);
    assert_eq!(node.cli(&["status"])["metrics"]["dials"], 200);
    node.load(json!([]));
    wait(3, || count() <= baseline);
}

#[test]
fn test_canonical_origins() {
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let mut node = Node::new(root.path(), "state", &[], Some(&ca));
    node.start();
    let revision = &node.cli(&["status"])["revision"];
    for (scheme, port) in [("https", 443), ("http", 80)] {
        let url = format!("{scheme}://127.0.0.1");
        let review = node.cli(&["plan", "--host", "Example.test.", "--upstream", &url]);
        let site = &review["after"][0];
        assert_eq!(site["host"], "example.test");
        assert_eq!(
            site["routes"][0]["upstreams"],
            json!([format!("{url}:{port}")])
        );
    }
    assert_eq!(&node.cli(&["status"])["revision"], revision);
    assert!(ca.lock().attempts.is_empty());
}

#[test]
fn test_failure_threshold() {
    let root = tempdir().unwrap();
    let mut node = Node::new(root.path(), "state", &["--max-fails", "0"], None);
    node.start();
    let host = "threshold.test";
    let (offline, endpoint) = offline_origin();
    let url = format!("http://127.0.0.1:{endpoint}");
    let plan = node.cli(&[
        "plan",
        "--host",
        host,
        "--https",
        "local",
        "--upstream",
        &url,
    ]);
    assert_eq!(plan["restart_settings"]["max_fails"], 0);
    node.apply(plan["plan_id"].as_str().unwrap());
    for _ in 0..5 {
        assert_eq!(node.get(host, "/").status, 502);
    }
    let stats = &node.cli(&["status"])["sites"][0]["upstreams"]["/"][0];
    assert_eq!(stats["failures"], 5);
    assert!(stats["cooldown_ms"].is_null());
    drop(offline);
    let app = Origin::bind("available", "127.0.0.1", endpoint);
    let response = node.get(host, "/");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, app.body);
    assert_eq!(
        node.cli(&["status"])["sites"][0]["upstreams"]["/"][0]["failures"],
        0
    );
    node.stop();
    drop(app);
    let mut node = Node::new(root.path(), "state", &["--max-fails", "1"], None);
    node.start();
    for status in [502, 503] {
        assert_eq!(node.get(host, "/").status, status);
    }
}

#[test]
fn test_closed_idle_origin() {
    let (seen, peers) = mpsc::channel();
    let (closed, retired) = mpsc::channel();
    let app = Server::new(move |mut stream| {
        while matches!(stream.peek(&mut [0]), Ok(1)) {
            let head = read_head(&mut stream);
            let end = head.starts_with("GET /end ");
            let lost = head.starts_with("GET /lost ");
            seen.send((stream.peer_addr().unwrap(), head)).unwrap();
            if lost {
                // Fail after receiving the request on a reused connection.
                break;
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\none")
                .unwrap();
            if end {
                stream.shutdown(std::net::Shutdown::Write).unwrap();
                // Observe the proxy close its end before testing the next checkout.
                assert_eq!(stream.peek(&mut [0]).unwrap(), 0);
                closed.send(()).unwrap();
                break;
            }
        }
    });
    let root = tempdir().unwrap();
    let mut node = Node::new(root.path(), "state", &[], None);
    node.start();
    let host = "reuse.test";
    node.apply(&node.plan(host, &app.url, &["--https", "local"]));
    for path in ["/", "/end", "/", "/lost", "/"] {
        let response = node.get(host, path);
        if path == "/lost" {
            assert_eq!(response.status, 502);
            continue;
        }
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"one");
        if path == "/end" {
            retired.recv_timeout(Duration::from_secs(4)).unwrap();
        }
    }
    let seen: Vec<_> = peers
        .try_iter()
        .map(|(peer, head)| {
            assert!(head.lines().next().unwrap().ends_with(" HTTP/1.1"));
            assert!(!head.to_ascii_lowercase().contains("\r\nconnection:"));
            peer
        })
        .collect();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[0], seen[1]);
    assert_ne!(seen[1], seen[2]);
    assert_eq!(seen[2], seen[3]);
    assert_ne!(seen[3], seen[4]);
    let metrics = &node.cli(&["status"])["metrics"];
    assert_eq!(metrics["attempts"], 5);
    assert_eq!(metrics["dials"], 3);
}
