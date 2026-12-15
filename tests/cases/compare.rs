//! Loopback comparisons on an isolated Linux host. SOAK_WINDOWS sets measured
//! windows in addition to one warm-up window of the same size.
use crate::support::*;
use rustix::param::{clock_ticks_per_second, page_size};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Default, serde::Serialize)]
pub(super) struct Usage {
    pub cpu: f64,
    rss_kib: usize,
    fds: usize,
}

pub(super) fn require_procfs() {
    assert!(
        std::path::Path::new("/proc/self/stat").is_file(),
        "run this comparison in a Linux guest with procfs"
    );
}

pub(super) fn usage(pid: u32) -> Usage {
    // Include all direct workers. A reload can retire a worker during a sample.
    let mut pids = BTreeSet::from([pid]);
    for task in fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let children = task.unwrap().path().join("children");
        match fs::read_to_string(children) {
            Ok(list) => pids.extend(
                list.split_ascii_whitespace()
                    .map(|id| id.parse::<u32>().unwrap()),
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => panic!("{e}"),
        }
    }
    let mut sample = Usage::default();
    for id in pids {
        let read = || -> io::Result<_> {
            let stat = fs::read_to_string(format!("/proc/{id}/stat"))?;
            let fds = fs::read_dir(format!("/proc/{id}/fd"))?.count();
            // Field 2 can itself contain parentheses and spaces.
            let fields: Vec<_> = stat
                .rsplit_once(')')
                .unwrap()
                .1
                .split_ascii_whitespace()
                .collect();
            let ticks = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
            let pages = fields[21].parse::<usize>().unwrap();
            Ok((ticks, pages, fds))
        };
        match read() {
            Ok((ticks, pages, fds)) => {
                sample.cpu += ticks as f64 / clock_ticks_per_second() as f64;
                sample.rss_kib += pages * page_size() / 1024;
                sample.fds += fds;
            }
            Err(e) if id != pid && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => panic!("reading /proc/{id}: {e}"),
        }
    }
    sample
}

fn millis(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

pub(super) fn percentiles(samples: &mut [f64]) -> [f64; 3] {
    samples.sort_unstable_by(f64::total_cmp);
    [50, 95, 99].map(|p| samples[samples.len() * p / 100])
}

fn bench(pid: u32, port: u16, each: usize, clients: usize) {
    let before = usage(pid);
    let start = Instant::now();
    let (samples, during) = thread::scope(|scope| {
        let jobs: Vec<_> = (0..clients)
            .map(|_| {
                scope.spawn(|| {
                    let mut samples = Vec::with_capacity(each);
                    let mut connection = None;
                    for _ in 0..each {
                        let sent = Instant::now();
                        let socket = connection.get_or_insert_with(|| BufReader::new(tcp(port)));
                        socket
                            .get_mut()
                            .write_all(b"GET /health HTTP/1.1\r\nHost: a.test\r\n\r\n")
                            .unwrap();
                        let head = read_head(socket);
                        let first = millis(sent);
                        let response = response_from_head(&head, socket);
                        let ok = response.status == 200 && response.body == [b'A'; 1024];
                        samples.push((first, millis(sent), ok));
                        if response
                            .header("connection")
                            .is_some_and(|h| h.eq_ignore_ascii_case("close"))
                        {
                            connection = None;
                        }
                    }
                    samples
                })
            })
            .collect();
        let during = (clients > 4).then(|| {
            thread::sleep(Duration::from_millis(200));
            usage(pid)
        });
        let replies: Vec<_> = jobs.into_iter().flat_map(|j| j.join().unwrap()).collect();
        (replies, during)
    });
    let elapsed = start.elapsed().as_secs_f64();
    let after = usage(pid);
    let errors = samples.iter().filter(|s| !s.2).count();
    let mut first: Vec<_> = samples.iter().map(|s| s.0).collect();
    let mut complete: Vec<_> = samples.iter().map(|s| s.1).collect();
    first.sort_unstable_by(f64::total_cmp);
    let median = (first[first.len() / 2] + first[(first.len() - 1) / 2]) / 2.;
    println!(
        "{}",
        json!({
            "n":samples.len(), "per_s":(samples.len() as f64/elapsed).round(), "errors":errors,
            "ttfb_p50":median,"latency_ms":percentiles(&mut complete),"cpu_s":after.cpu-before.cpu,
            "rss_kib":after.rss_kib,"fds":after.fds,"during":during
        })
    );
    assert_eq!(samples.len(), clients * each);
    assert_eq!(errors, 0);
}

fn soak(target: &Target, app: &Origin, windows: usize) {
    const CLIENTS: usize = 32;
    const EACH: usize = 200;
    let proxy = server(target, &[("a.test", &app.url)], Profile::default());
    let name = target.name;
    let idle = usage(proxy.pid());
    println!("{name} idle {idle:?}");
    for window in 0..=windows {
        app.clear_seen();
        println!("{name} window {window} (0 is warmup)");
        bench(proxy.pid(), proxy.port, EACH, CLIENTS);
        let seen = app.seen();
        assert_eq!(seen.len(), CLIENTS * EACH);
        for (path, fields) in seen {
            assert_eq!(path, "/health");
            assert!(fields.iter().any(|(k, v)| k == "host" && v == "a.test"));
        }
    }
    let expected = CLIENTS * EACH * (windows + 1);
    if let Some(node) = &proxy.node {
        let metrics = &node.cli(&["status"])["metrics"];
        println!("{name} final {metrics}");
        assert_eq!(metrics["attempts"], expected);
        assert_eq!(metrics["completed"], expected);
        for field in [
            "active",
            "aborted",
            "truncated",
            "saturated",
            "log_drops",
            "log_write_errors",
        ] {
            assert_eq!(metrics[field], 0, "{field}");
        }
    }
    thread::sleep(Duration::from_secs(22));
    println!("{name} after 22s idle {:?}", usage(proxy.pid()));
    // A connection may have just missed an idle expiry sweep.
    thread::sleep(Duration::from_secs(20));
    let final_usage = usage(proxy.pid());
    println!("{name} after 42s idle {final_usage:?}");
    if let Some(node) = &proxy.node {
        assert!(final_usage.fds <= idle.fds, "{idle:?} -> {final_usage:?}");
        let metrics = &node.cli(&["status"])["metrics"];
        assert_eq!(metrics["log_written"], expected);
        assert_eq!(metrics["log_queue"], 0);
        assert_eq!(metrics["log_drops"], 0);
        let mut records = 0;
        for line in BufReader::new(fs::File::open(&node.log).unwrap()).lines() {
            let record: Value = serde_json::from_str(&line.unwrap()).unwrap();
            assert_eq!(record["status"], 200);
            assert_eq!(record["outcome"], "complete");
            assert_eq!(record["sent"], 1024);
            records += 1;
        }
        println!("{name} verified {records} access records");
        assert_eq!(records, expected);
    }
}

// Keep the original response open across both route reloads and DNS changes.
pub(super) fn during_stream(port: u16, host: &str, app: &Origin, change: impl FnOnce()) {
    app.pause();
    let mut socket = BufReader::new(tcp(port));
    write!(
        socket.get_mut(),
        "GET /stream HTTP/1.1\r\nHost: {host}\r\n\r\n"
    )
    .unwrap();
    let head = read_head(&mut socket);
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    let mut prefix = Vec::new();
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        socket.read_until(b'\n', &mut prefix).unwrap();
    }
    let mut first = [0; 9];
    socket.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"data: 1\n\n");
    change();
    app.resume();
    prefix.extend_from_slice(&first);
    let body = read_body(&head, &mut prefix.as_slice().chain(socket));
    assert_eq!(&body[..9], &first);
    assert_eq!(body[9..], app.body);
}

fn exercise(target: &Target, a: &Origin, b: &Origin, c: &Origin) {
    let (_guard, unavailable) = offline_origin();
    let closed = format!("http://127.0.0.1:{unavailable}");
    let sites = [
        ("a.test", a.url.as_str()),
        ("b.test", b.url.as_str()),
        ("failed.test", &closed),
    ];
    let mut proxy = server(target, &sites, Profile::default());
    let addr = proxy.port;
    let pid = proxy.pid();
    assert_eq!(request(addr, "a.test", "/").body, a.body);
    println!("{} idle {:?}", target.name, usage(pid));
    assert_eq!(request(addr, "unknown.test", "/").status, 404);
    assert_eq!(request(addr, "b.test", "/").body, b.body);
    let path = "/x%2Fy?q=a%2Bb";
    assert_eq!(request(addr, "a.test", path).body, a.body);
    assert_eq!(a.seen().last().unwrap().0, path);
    assert_eq!(request(addr, "failed.test", "/").status, 502);
    let head = wire(
        addr,
        b"HEAD / HTTP/1.1\r\nHost: a.test\r\nConnection: close\r\n\r\n",
    );
    assert!(head.starts_with(b"HTTP/1.1 200 "));
    assert_eq!(
        head.windows(4).position(|w| w == b"\r\n\r\n"),
        Some(head.len() - 4)
    );
    let empty = request(addr, "a.test", "/empty");
    assert_eq!(empty.status, 204);
    assert!(empty.body.is_empty());
    let trailer = request(addr, "a.test", "/trail");
    assert_eq!(trailer.body, b"abc");
    assert_eq!(trailer.all("set-cookie").len(), 2);

    let mut spoof = tcp(addr);
    spoof.write_all(b"GET / HTTP/1.1\r\nHost: a.test\r\nX-Forwarded-For: 192.0.2.1\r\nConnection: X-Remove\r\nX-Remove: sample\r\n\r\n").unwrap();
    assert_eq!(read_response(&mut spoof).body, a.body);
    drop(spoof);
    let seen = a.seen();
    let fields = &seen.last().unwrap().1;
    for field in ["x-remove", "x-forwarded-for"] {
        println!("{field} {:?}", fields.iter().find(|(k, _)| k == field));
    }

    let mut ws = tcp(addr);
    ws.write_all(&websocket_request("a.test", "/upgrade"))
        .unwrap();
    assert!(read_head(&mut ws).starts_with("HTTP/1.1 101 "));
    let mut frame = [0; 3];
    ws.read_exact(&mut frame).unwrap();
    assert_eq!(&frame, b"\x81\x01a");
    ws.write_all(b"\x81\x81\x00\x00\x00\x00x").unwrap();
    ws.read_exact(&mut frame).unwrap();
    assert_eq!(&frame, b"\x81\x01x");
    drop(ws);
    bench(pid, addr, 50, 4);
    for _ in 0..2 {
        bench(pid, addr, 500, 4);
    }

    let mut start = Instant::now();
    during_stream(addr, "a.test", a, || {
        start = Instant::now();
        proxy.reload("a.test", &c.url);
        wait(12, || request(addr, "a.test", "/").body == c.body);
        assert_eq!(request(addr, "b.test", "/").body, b.body);
    });
    println!(
        "stream, edit, B isolation PASS, observed ms {:.1}",
        millis(start)
    );
    if let Some(node) = &proxy.node {
        let mut peak = 0;
        for i in 0..120 {
            let selected = if i % 2 == 0 { c } else { a };
            node.apply(&node.plan("a.test", &selected.url, &[]));
            selected.pause();
            let mut socket = tcp(addr);
            socket
                .write_all(b"GET /stream HTTP/1.1\r\nHost: a.test\r\n\r\n")
                .unwrap();
            socket.read_exact(&mut [0]).unwrap();
            drop(socket);
            let metrics = &node.cli(&["status"])["metrics"];
            peak = peak.max(metrics["log_queue"].as_u64().unwrap());
            selected.resume();
        }
        wait(12, || node.cli(&["status"])["metrics"]["active"] == 0);
        println!(
            "sampled maximum log queue {peak}, after 120 edits {}",
            node.cli(&["status"])["metrics"]
        );
        bench(pid, addr, 500, 4);
    }
}

#[test]
#[ignore = "requires Linux procfs and an isolated benchmark host"]
fn compare() {
    require_procfs();
    let windows = std::env::var("SOAK_WINDOWS")
        .map(|w| w.parse::<usize>().unwrap())
        .unwrap_or(0);
    let a = Origin::new(&"A".repeat(1024));
    if windows > 0 {
        for target in binaries() {
            soak(&target, &a, windows);
        }
        return;
    }
    let b = Origin::new("B");
    let c = Origin::new("C");
    c.resume();
    for target in binaries() {
        a.clear_seen();
        exercise(&target, &a, &b, &c);
    }
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let mut node = Node::new(root.path(), "state", &[], Some(&ca));
    node.start();
    node.apply(&node.plan("a.test", &a.url, &[]));
    node.ready("a.test");
    let mut times: Vec<_> = (0..50)
        .map(|_| {
            let start = Instant::now();
            let _session = node.connect("a.test", false).unwrap();
            millis(start)
        })
        .collect();
    println!("fresh TCP + context + TLS ms {:?}", percentiles(&mut times));
    node.stop();
}
