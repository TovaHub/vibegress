//! HTTPS end-to-end tests across real process restarts, with an isolated issuer.
use crate::support::*;
use openssl::pkey::PKey;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn fixture() -> (TempDir, Ca, Node) {
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let node = Node::new(root.path(), "state", &[], Some(&ca));
    (root, ca, node)
}

fn pending_order(node: &Node) -> (PathBuf, Value) {
    let mut pending = fs::read_dir(&node.state)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("pending"))
        .filter(|path| path.is_file());
    let path = pending.next().expect("saved order after finalization");
    assert!(pending.next().is_none());
    let saved = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    (path, saved)
}

fn check_permissions(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            check_permissions(&path);
        } else if path.is_file() {
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "exposed state file {path:?}");
        }
    }
}

fn check_redirect(node: &Node, host: &str, path: &str) {
    let response = node.get(host, path);
    assert_eq!(response.status, 308);
    let url = format!("https://{host}:{}{path}", node.tls);
    assert_eq!(response.header("Location"), Some(url.as_str()));
}

// Read the first event before issuing an edit. The origin holds the rest
// until the test has independently observed the new routing decision.
fn open_stream(node: &Node, host: &str, origin: &Origin) -> Tls {
    const FIRST_EVENT: &[u8] = b"data: 1\n\n";
    let mut stream = node.connect(host, false).unwrap();
    stream
        .sock
        .set_read_timeout(Some(Duration::from_secs(25)))
        .unwrap();
    write!(stream, "GET /stream HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let head = read_head(&mut stream);
    assert!(head.starts_with("HTTP/1.1 200 "));
    let length = format!("Content-Length: {}", FIRST_EVENT.len() + origin.body.len());
    assert!(head.lines().any(|line| line.eq_ignore_ascii_case(&length)));
    let mut prefix = [0; FIRST_EVENT.len()];
    stream.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, FIRST_EVENT);
    stream
}

fn finish_stream(mut stream: Tls, origin: &Origin) {
    origin.resume();
    let mut body = vec![0; origin.body.len()];
    stream.read_exact(&mut body).unwrap();
    assert_eq!(body, origin.body);
}

#[test]
fn test_journey_and_finalization_crash() {
    let (_root, ca, mut node) = fixture();
    let original = Origin::new("original");
    let other = Origin::new("other");
    let new = Origin::new("new");
    let (a, b) = ("a.test", "b.test");
    node.start();
    let plan = node.plan(b, &other.url, &[]);
    assert!(ca.lock().attempts.is_empty());
    assert_eq!(node.get("unknown.test", "/").status, 404);
    assert!(node.connect("unknown.test", false).is_err());
    node.apply(&plan);
    let original_b = node.ready(b);

    ca.lock().hold.insert(a.into());
    let plan = node.plan(a, &original.url, &[]);
    node.apply(&plan);
    assert_eq!(node.get(a, "/").status, 503);
    wait(12, || ca.lock().finals.len() == 2);
    node.kill();
    let (_, saved) = pending_order(&node);
    assert_eq!(saved["url"], format!("{}/order/2", ca.url));
    let key = PKey::private_key_from_pem(saved["key"].as_str().unwrap().as_bytes()).unwrap();
    assert!(key.public_eq(&ca.lock().certs["2"].public_key().unwrap()));
    ca.release();
    node.start();
    let original_a = node.ready(a);
    assert_eq!(original_a, digest(ca.lock().certs["2"].to_der().unwrap()));
    assert_eq!(ca.lock().finals, ["1", "2"]);
    assert_eq!(ca.lock().attempts, [b, a]);
    let base = node.apply(&plan);
    assert_eq!(base["replayed"], true);
    check_redirect(&node, a, "/x%2Fy?q=1");

    let stream = open_stream(&node, a, &original);
    let stale = node.plan(b, &new.url, &[]);
    let change = node.plan(a, &new.url, &[]);
    let edited = node.apply(&change);
    assert_eq!(node.https(a, "/").body, b"new");
    assert_eq!(node.https(b, "/").body, b"other");
    node.expect(&["apply", "--plan", &stale], "stale_plan");
    finish_stream(stream, &original);

    let rollback = node.cli(&["plan", "--rollback-to", base["revision"].as_str().unwrap()]);
    assert_eq!(rollback["before"].as_array().unwrap().len(), 1);
    assert_eq!(rollback["before"][0]["host"], a);
    let restored = node.apply(rollback["plan_id"].as_str().unwrap());
    assert_ne!(restored["revision"], base["revision"]);
    assert_ne!(restored["revision"], edited["revision"]);
    node.expect(&["apply", "--plan", &stale], "stale_plan");
    node.stop();
    node.start();
    assert_eq!(node.apply(&change)["revision"], edited["revision"]);
    assert_eq!(node.cli(&["status"])["revision"], restored["revision"]);
    for (name, expected, leaf) in [(a, &original, original_a), (b, &other, original_b)] {
        assert_eq!(node.ready(name), leaf);
        assert_eq!(node.https(name, "/").body, expected.body);
    }
    assert_eq!(ca.lock().orders.len(), 2);
    node.stop();
    check_permissions(&node.state);
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn test_renewal_and_rate_limit() {
    let (_root, ca, mut node) = fixture();
    let app = Origin::new("original");
    let other = Origin::new("other");
    let host = "renew.test";
    ca.lock().window = 2;
    node.start();
    let base = node.apply(&node.plan(host, &app.url, &[]));
    let old = node.ready(host);
    wait(12, || ca.lock().ari > 0);
    ca.lock().window = 3;
    wait(15, || node.cert(host)["fingerprint"] != old);
    assert_eq!(ca.lock().orders.len(), 2);
    assert!(ca.lock().orders["2"].get("replaces").is_some());
    assert_eq!(node.cli(&["status"])["revision"], base["revision"]);
    let current = node.ready(host);
    assert_ne!(current, old);
    ca.lock().ratelimit.insert(host.into());
    wait(15, || node.cert(host)["state"] == "degraded");
    let status = node.cert(host);
    assert_eq!(status["error"], "issuer_backoff");
    let retry = status["retry_at"].as_u64().unwrap();
    assert!(retry > now() + 75);
    node.stop();
    node.start();
    assert_eq!(node.cert(host)["fingerprint"], current);
    assert_eq!(node.cert(host)["retry_at"], retry);
    assert_eq!(node.https(host, "/").body, b"original");
    assert_eq!(ca.lock().attempts.len(), 3);

    node.cli(&["block", "--host", host, "--fingerprint", &current]);
    assert_eq!(node.get(host, "/").status, 503);
    node.apply(&node.plan("unrelated.test", &other.url, &["--https", "local"]));
    let rollback = node.cli(&["plan", "--rollback-to", base["revision"].as_str().unwrap()]);
    node.apply(rollback["plan_id"].as_str().unwrap());
    node.stop();
    node.start();
    assert_eq!(node.get(host, "/").status, 503);
    assert!(node.connect(host, false).is_err());
}

#[test]
fn test_bounded_ca_and_lost_replies() {
    let (_root, ca, mut node) = fixture();
    let app = Origin::new("original");
    ca.lock().lose_account = true;
    node.start();
    node.apply(&node.plan("one.test", &app.url, &[]));
    wait(12, || node.cert("one.test")["error"].is_string());
    ca.lock().lose_order = true;
    node.apply(&node.plan("two.test", &app.url, &[]));
    wait(12, || node.cert("two.test")["error"] == "order_uncertain");
    assert_eq!(ca.lock().accounts, [false, true]);
    node.stop();
    node.start();
    assert_eq!(node.cert("two.test")["error"], "order_uncertain");
    ca.lock().oversize.insert("large.test".into());
    ca.lock().slow.insert("slow.test".into());
    for host in ["large.test", "slow.test", "ok.test"] {
        node.apply(&node.plan(host, &app.url, &[]));
    }
    node.ready("ok.test");
    assert_eq!(node.https("ok.test", "/").body, b"original");
    wait(12, || node.cert("large.test")["error"].is_string());
    wait(15, || node.cert("slow.test")["error"].is_string());
    for host in ["two.test", "large.test"] {
        assert_eq!(ca.lock().attempts.iter().filter(|h| *h == host).count(), 1);
    }
}

#[test]
fn test_credential_and_route_races() {
    let (_root, ca, mut node) = fixture();
    let app = Origin::new("original");
    let other = Origin::new("other");
    let host = "race.test";
    ca.lock().hold.insert(host.into());
    node.start();
    node.apply(&node.plan(host, &app.url, &[]));
    wait(12, || ca.lock().finals.len() == 1);
    let delete = node.cli(&["plan", "--host", host, "--delete"]);
    node.apply(delete["plan_id"].as_str().unwrap());
    ca.lock().hold.clear();
    ca.release();
    node.apply(&node.plan(host, &other.url, &[]));
    let leaf = node.ready(host);
    assert_eq!(leaf, digest(ca.lock().certs["2"].to_der().unwrap()));
    assert_eq!(node.https(host, "/").body, b"other");
    node.stop();
    node.start();
    assert_eq!(node.ready(host), leaf);
    assert_eq!(ca.lock().orders.len(), 2);
}

#[test]
fn test_combined_renewal_stream_failure_restart() {
    let (_root, ca, mut node) = fixture();
    let original = Origin::new("original");
    let other = Origin::new("other");
    let new = Origin::new("new");
    let host = "joint.test";
    ca.lock().window = 1;
    node.start();
    node.apply(&node.plan("other.test", &other.url, &["--https", "local"]));
    node.apply(&node.plan(host, &original.url, &[]));
    let first = node.ready(host);
    let stream = open_stream(&node, host, &original);
    let approved = node.plan(host, &new.url, &[]);
    wait(12, || ca.lock().orders.len() >= 2);
    ca.lock().window = 2400;
    wait(14, || node.cert(host)["fingerprint"] != first);
    let renewed = node.ready(host);
    assert_ne!(renewed, first);

    // A certificate-only publication must preserve the approved route edit.
    node.apply(&approved);
    assert_eq!(node.https(host, "/").body, b"new");
    let (_reservation, offline_port) = offline_origin();
    let offline = format!("http://127.0.0.1:{offline_port}");
    node.apply(&node.plan("bad.test", &offline, &["--https", "local"]));
    assert_eq!(node.get("bad.test", "/").status, 502);
    assert_eq!(node.get("other.test", "/").body, b"other");
    finish_stream(stream, &original);
    node.stop();
    node.start();
    assert_eq!(node.ready(host), renewed);
    assert_eq!(node.https(host, "/").body, b"new");
    assert_eq!(node.get("other.test", "/").body, b"other");
    assert_eq!(ca.lock().orders.len(), 2);
}

#[test]
fn test_origin_tls_and_bad_credentials() {
    let (_root, ca, mut node) = fixture();
    let acceptor = ca.acceptor("localhost");
    let upstream = Server::new(move |socket| {
        let Ok(mut tls) = acceptor.accept(socket) else {
            // The second connection must reject a mismatched certificate.
            return;
        };
        let head = read_head(&mut tls);
        let (_, _, fields) = parse_request(&head);
        let (_, host) = fields.iter().find(|(name, _)| name == "host").unwrap();
        write!(
            tls,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{host}",
            host.len()
        )
        .unwrap();
        let _ = tls.shutdown();
    });
    node.start();
    let target = |name: &str| {
        let url = format!("https://{name}:{}", upstream.port);
        node.apply(&node.plan("app.test", &url, &["--https", "local"]));
    };
    target("localhost");
    assert_eq!(node.get("app.test", "/").body, b"app.test");
    target("127.0.0.1");
    assert_eq!(node.get("app.test", "/").status, 502);
    assert!(ca.lock().orders.is_empty());
}

#[test]
fn test_incomplete_credential_publication() {
    let (_root, ca, mut node) = fixture();
    let app = Origin::new("trusted");
    let host = "storage.test";
    ca.lock().hold.insert(host.into());
    node.start();
    node.apply(&node.plan(host, &app.url, &[]));
    wait(12, || ca.lock().finals == ["1"]);
    node.kill();
    ca.release();
    let (pending, saved) = pending_order(&node);
    assert_eq!(saved["url"], format!("{}/order/1", ca.url));

    // Occupy the bundle destination after signing but before publication.
    let chain = String::from_utf8(ca.lock().certs["1"].to_pem().unwrap()).unwrap();
    let bundle = json!({"chain": chain, "key": saved["key"]});
    let blocked = pending.with_file_name(digest(serde_json::to_vec(&bundle).unwrap()));
    fs::create_dir(&blocked).unwrap();
    node.start();
    wait(12, || {
        node.cert(host)["error"] == "bundle_or_storage_invalid"
    });
    assert_eq!(node.get(host, "/").status, 503);
    assert!(pending.exists());
    node.stop();
    fs::remove_dir(blocked).unwrap();
    node.start();
    let recovered = node.ready(host);
    assert_eq!(recovered, digest(ca.lock().certs["1"].to_der().unwrap()));
    assert_eq!(node.https(host, "/").body, b"trusted");
    assert_eq!(ca.lock().orders.len(), 1);
    assert_eq!(ca.lock().finals, ["1"]);
    assert!(!pending.exists());
}

#[test]
fn test_handshake_isolation() {
    let (_root, ca, mut node) = fixture();
    let app = Origin::new("secure");
    let host = "secure.test";
    node.start();
    node.apply(&node.plan(host, &app.url, &[]));
    node.ready(host);
    check_redirect(&node, host, "/go%2Fhere?q=1");
    let mut client = node.connect(host, false).unwrap();
    let mut stalled = tcp(node.tls);
    stalled
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    assert!(node.connect("unknown.test", false).is_err());
    assert_eq!(stalled.read(&mut [0]).unwrap(), 0);
    write!(
        client,
        "GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    assert_eq!(read_response(&mut client).body, b"secure");
    assert_eq!(node.https(host, "/").body, b"secure");
    assert_eq!(ca.lock().attempts.len(), 1);
}

// Shift only the service's wall clock. The CA and timeout budgets stay on
// real time so a jump can exercise renewal without changing the test runner.
fn install_clock(node: &mut Node, root: &Path) -> PathBuf {
    let library = std::env::var_os("VIBEGRESS_FAKETIME")
        .map(PathBuf::from)
        .or_else(|| {
            fs::read_dir("/usr/lib")
                .unwrap()
                .flatten()
                .map(|dir| dir.path().join("faketime/libfaketime.so.1"))
                .find(|path| path.is_file())
        })
        .expect("install libfaketime or specify VIBEGRESS_FAKETIME");
    assert!(library.is_file());
    let clock = root.join("clock");
    fs::write(&clock, "+0\n").unwrap();
    node.env.extend([
        ("LD_PRELOAD".into(), library.display().to_string()),
        (
            "FAKETIME_TIMESTAMP_FILE".into(),
            clock.display().to_string(),
        ),
        ("FAKETIME_NO_CACHE".into(), "1".into()),
        ("FAKETIME_DONT_FAKE_MONOTONIC".into(), "1".into()),
    ]);
    clock
}

fn set_clock(clock: &Path, seconds: u64) {
    let tmp = clock.with_extension("tmp");
    fs::write(&tmp, format!("+{seconds}\n")).unwrap();
    fs::rename(tmp, clock).unwrap();
}

#[test]
#[ignore = "requires Linux libfaketime"]
fn test_ari_clock_and_expiry() {
    let (root, ca, mut node) = fixture();
    let app = Origin::new("original");
    let host = "clock.test";
    let clock = install_clock(&mut node, root.path());
    ca.lock().window = 1400;
    node.start();
    node.apply(&node.plan(host, &app.url, &[]));
    node.ready(host);
    wait(12, || {
        let reads = ca.lock().ari;
        reads >= 1 && node.cert(host)["renew_at"].as_u64().unwrap() < now() + 1600
    });
    let old = node.cert(host)["renew_at"].as_u64().unwrap();
    ca.lock().window = 2000;
    set_clock(&clock, 180);
    wait(12, || {
        node.cert(host)["renew_at"].as_u64().unwrap() > old + 500
    });
    let renewal = node.cert(host)["renew_at"].as_u64().unwrap();
    assert_eq!(ca.lock().orders.len(), 1);

    // The new window lies beyond expiry. The previous renewal date survives.
    ca.lock().window = 5000;
    set_clock(&clock, 400);
    wait(12, || {
        let reads = ca.lock().ari;
        reads == 3 && node.cert(host)["working"] == false
    });
    assert_eq!(node.cert(host)["renew_at"], renewal);
    assert!(renewal < now() + 2200);
    assert_eq!(ca.lock().orders.len(), 1);
    set_clock(&clock, 4200);
    wait(12, || node.get(host, "/").status == 503);
    assert!(node.connect(host, false).is_err());
    assert_eq!(ca.lock().ari, 3);
}

#[test]
#[ignore = "requires Linux libfaketime"]
fn test_uncertain_order_ceiling() {
    let (root, ca, mut node) = fixture();
    let app = Origin::new("capped");
    let host = "ceiling.test";
    let clock = install_clock(&mut node, root.path());
    let mut last_retry = 0;
    for (index, offset) in [0, 80, 230, 460, 650].into_iter().enumerate() {
        ca.lock().lose_order = true;
        set_clock(&clock, offset);
        node.start();
        if index == 0 {
            node.apply(&node.plan(host, &app.url, &[]));
        }
        wait(12, || {
            node.cert(host)["retry_at"].as_u64().unwrap() > last_retry
        });
        let status = node.cert(host);
        last_retry = status["retry_at"].as_u64().unwrap();
        assert_eq!(status["error"], "order_uncertain");
        assert_eq!(ca.lock().attempts.len(), (index + 1).min(3));
        assert!(ca.lock().finals.is_empty());
        assert_eq!(node.get(host, "/").status, 503);
        node.stop();
    }
}
