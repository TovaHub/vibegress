//! Exercise actual client upload and origin response deadlines with a real clock.

use crate::support::*;
use aws_lc_rs::digest::{SHA256, digest as hash};
use std::{
    collections::HashMap,
    io::{BufReader, ErrorKind, Read, Write},
    net::TcpStream,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const HOST: &str = "upload.test";
const BLOCK: usize = 4096;
const COUNT: usize = 137;
const TOTAL: usize = BLOCK * COUNT;

#[derive(Default)]
struct Receipt {
    attempts: usize,
    received: usize,
    closed: bool,
}

type Receipts = Arc<Mutex<HashMap<String, Receipt>>>;

fn receiver(receipts: Receipts) -> Server {
    Server::new(move |socket| {
        socket
            .set_read_timeout(Some(Duration::from_secs(100)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        loop {
            let head = read_head(&mut reader);
            if head.is_empty() {
                return;
            }
            let (method, path, fields) = parse_request(&head);
            if method == "GET" {
                reader
                    .get_mut()
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nready")
                    .unwrap();
                continue;
            }
            assert_eq!(method, "POST");
            let length = fields
                .iter()
                .find(|(name, _)| name == "content-length")
                .unwrap()
                .1
                .parse::<usize>()
                .unwrap();
            receipts
                .lock()
                .unwrap()
                .entry(path.into())
                .or_default()
                .attempts += 1;
            let mut body = vec![0; length];
            let mut received = 0;
            for block in body.chunks_mut(BLOCK) {
                if let Err(e) = reader.read_exact(block) {
                    assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
                    return;
                }
                received += block.len();
                receipts.lock().unwrap().get_mut(path).unwrap().received = received;
            }
            if path == "/silent" {
                assert_eq!(reader.read(&mut [0]).unwrap(), 0);
                receipts.lock().unwrap().get_mut(path).unwrap().closed = true;
                return;
            }
            let mut reply = b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\n".to_vec();
            reply.extend_from_slice(hash(&SHA256, &body).as_ref());
            reader.get_mut().write_all(&reply).unwrap();
        }
    })
}

fn post(port: u16, path: &str, len: usize) -> TcpStream {
    let mut socket = tcp(port);
    socket.set_nodelay(true).unwrap();
    write!(
        socket,
        "POST {path} HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    socket
}

fn initial_block(receipts: &Receipts, path: &str) {
    wait(3, || {
        receipts
            .lock()
            .unwrap()
            .get(path)
            .is_some_and(|r| r.received == BLOCK)
    });
}

fn upload(receipts: &Receipts, port: u16, path: &str, interval: Duration) {
    let block: Vec<u8> = (0..=255).cycle().take(BLOCK).collect();
    let mut sock = post(port, path, TOTAL);
    let start = Instant::now();
    for i in 0..COUNT {
        // An early reply means the proxy expired an upload still making progress.
        let due = start + interval * i as u32;
        if let Some(delay) = due
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        {
            sock.set_read_timeout(Some(delay)).unwrap();
            match sock.peek(&mut [0]) {
                Ok(_) => break,
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => (),
                Err(e) => panic!("waiting to upload {path}: {e}"),
            }
        }
        sock.write_all(&block).unwrap();
        if i == 0 && !interval.is_zero() {
            initial_block(receipts, path);
        }
    }
    sock.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    let response = read_response(&mut sock);
    let elapsed = start.elapsed();
    let map = receipts.lock().unwrap();
    let record = &map[path];
    println!(
        "{path} status={} elapsed={elapsed:?} received={}",
        response.status, record.received
    );
    assert_eq!(response.status, 200, "{path}");
    assert_eq!(
        response.body,
        hash(&SHA256, &block.repeat(COUNT)).as_ref(),
        "{path}"
    );
    assert_eq!(record.received, TOTAL);
    assert_eq!(record.attempts, 1);
    assert!(elapsed >= interval * (COUNT - 1) as u32);
}

fn stall(receipts: &Receipts, port: u16, path: &str, status: u16, seconds: u64) {
    // With one byte outstanding the client is paused. With a complete body
    // only the upstream response deadline should be running.
    let mut sock = post(port, path, BLOCK + usize::from(path == "/paused"));
    sock.set_read_timeout(Some(Duration::from_secs(seconds + 10)))
        .unwrap();
    let start = Instant::now();
    let block: Vec<u8> = (0..=255).cycle().take(BLOCK).collect();
    sock.write_all(&block).unwrap();
    initial_block(receipts, path);
    let response = read_response(&mut sock);
    let elapsed = start.elapsed();
    println!("{path} status={} elapsed={elapsed:?}", response.status);
    assert_eq!(response.status, status);
    let budget = Duration::from_secs(seconds);
    assert!(
        (budget - Duration::from_millis(100)..budget + Duration::from_secs(5)).contains(&elapsed)
    );
    assert_eq!(receipts.lock().unwrap()[path].attempts, 1);
    if path == "/silent" {
        wait(3, || receipts.lock().unwrap()[path].closed);
    }
}

#[test]
fn fast_upload() {
    let receipts = Receipts::default();
    let app = receiver(receipts.clone());
    let dir = tempdir().unwrap();
    let mut node = Node::new(dir.path(), "state", &[], None);
    node.start();
    node.apply(&node.plan(HOST, &app.url, &["--https", "local"]));
    upload(&receipts, node.port, "/fast", Duration::ZERO);
}

#[test]
#[ignore = "requires 90 seconds of real time, run separately in CI"]
fn uploads() {
    let receipts = Receipts::default();
    let app = receiver(receipts.clone());
    let mut endpoints = Vec::new();
    for target in binaries() {
        let proxy = server(&target, &[(HOST, &app.url)], Profile::default());
        upload(
            &receipts,
            proxy.port,
            &format!("/{}-fast", target.name),
            Duration::ZERO,
        );
        endpoints.push((target.name, proxy));
    }
    let node = endpoints
        .iter()
        .find_map(|(_, proxy)| proxy.node.as_ref())
        .unwrap();
    thread::scope(|scope| {
        for i in 1..=2 {
            for (name, proxy) in &endpoints {
                let port = proxy.port;
                let path = format!("/{name}-{i}");
                let receipts = &receipts;
                scope.spawn(move || upload(receipts, port, &path, Duration::from_millis(250)));
            }
        }
        scope.spawn(|| stall(&receipts, node.port, "/silent", 504, 30));
        scope.spawn(|| stall(&receipts, node.port, "/paused", 408, 90));
    });
    let status = node.cli(&["status", "--host", HOST]);
    let state = &status["sites"][0]["upstreams"]["/"][0];
    assert_eq!(state["active"], 0, "{state}");
    assert_eq!(state["failures"], 0, "{state}");
    for (_, proxy) in endpoints {
        let response = request(proxy.port, HOST, "/");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"ready");
    }
}
