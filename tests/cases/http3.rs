//! Exercise the live QUIC endpoint with a separate, certificate-verifying client.
use crate::support::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::UdpSocket,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

// BoringSSL (quiche) and OpenSSL (the test CA) export overlapping symbols.
// Keep the peer in its own process, lockfile and test-only build directory.
fn build_peer() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| PathBuf::from("target"), PathBuf::from)
        .join("http3-client");
    let mut build = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--manifest-path",
            "tests/http3-client/Cargo.toml",
            "--target-dir",
        ])
        .arg(&target)
        .spawn()
        .unwrap();
    assert!(finish(&mut build, 900).success());
    target.join("debug/vibegress-http3-client")
}

struct Peer {
    child: Child,
    events: BufReader<UnixStream>,
}

impl Peer {
    fn start(path: PathBuf, node: &Node, ca: &Ca) -> Self {
        let (events, out) = UnixStream::pair().unwrap();
        events
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let child = Command::new(path)
            .arg(node.tls.to_string())
            .arg(&ca.root)
            .stdin(Stdio::piped())
            .stdout(OwnedFd::from(out))
            .spawn()
            .expect("start quiche client");
        Self {
            child,
            events: BufReader::new(events),
        }
    }

    fn checkpoint(&mut self, expected: &str, action: impl FnOnce()) {
        let mut step = String::new();
        self.events
            .read_line(&mut step)
            .expect("quiche client stalled");
        assert_eq!(step.trim(), expected);
        action();
        self.child.stdin.as_mut().unwrap().write_all(b"+").unwrap();
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "requires CMake, libclang and a C++ compiler for the independent quiche peer"]
fn http3() {
    let peer = build_peer();
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let a = Origin::new("original");
    let mut b = Origin::new("new");
    let mut node = Node::new(root.path(), "state", &["--http3"], Some(&ca));
    {
        let _busy = UdpSocket::bind(("127.0.0.1", node.tls)).unwrap();
        let result = output(node.cmd().args(&node.args), 5);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success()
                && stderr
                    .to_ascii_lowercase()
                    .contains("address already in use"),
            "{stderr}"
        );
    }
    node.start();
    for (name, app) in [("a.test", &a), ("b.test", &b)] {
        node.apply(&node.plan(name, &app.url, &[]));
        node.ready(name);
    }
    assert_eq!(ca.lock().orders.len(), 2);
    let mut client = Peer::start(peer, &node, &ca);
    client.checkpoint("switch", || {
        let seen = a.seen();
        let cookies: Vec<_> = seen
            .iter()
            .find(|(path, _)| path == "/cookie")
            .unwrap()
            .1
            .iter()
            .filter(|(name, _)| name == "cookie")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(cookies, ["a=b; c=d"]);
        assert!(b.seen().is_empty());
        assert!(seen.iter().all(|(path, _)| path != "/invalid"));
        assert_eq!(a.upload(), ["3", "abc", "0", "x-end: yes"]);
        wait(12, || node.cli(&["status"])["metrics"]["active"] == 1);
        node.apply(&node.plan("a.test", &b.url, &[]));
    });
    client.checkpoint("large", || {
        b.set_body((0..=255u8).collect::<Vec<_>>().repeat(4096))
    });
    client.checkpoint("resume", || {
        b.set_body(b"new");
        assert_eq!(node.https("b.test", "/").body, b"new");
        a.resume();
    });
    client.checkpoint("recreate", || {
        let plan = node.cli(&["plan", "--host", "a.test", "--delete"]);
        node.apply(plan["plan_id"].as_str().unwrap());
        node.apply(&node.plan("a.test", &a.url, &[]));
        node.ready("a.test");
    });

    let mut orders = 0;
    client.checkpoint("restart", || {
        node.stop();
        orders = ca.lock().orders.len();
        a.pause();
        node.start();
    });
    client.checkpoint("drain", || {
        node.terminate();
        wait(12, || !node.state.join("admin.sock").exists());
        a.resume();
    });
    assert!(finish(&mut client.child, 5).success());
    assert!(finish(node.child.as_mut().unwrap(), 5).success());
    assert_eq!(ca.lock().orders.len(), orders);
}
