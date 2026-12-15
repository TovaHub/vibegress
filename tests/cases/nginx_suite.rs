//! Run the reviewed Test::Nginx cases unchanged against real loopback frontends.
//! Keep running after individual wire differences, then fail with the full list.

use crate::support::{
    replay::{self, END, Tap},
    *,
};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    panic::catch_unwind,
    sync::{Arc, Mutex},
    time::Duration,
};

struct Frontend {
    proxy: Proxy,
    origin: u16,
    client_ca: Option<Ca>,
    _relay: Option<Proxy>,
    _root: TempDir,
}

impl Frontend {
    fn new(target: &Target, origin: u16, profile: &str, tls: bool, relay: Option<&Target>) -> Self {
        let root = tempdir().unwrap();
        let mut ca = (tls || relay.is_some()).then(|| Ca::new(root.path()));
        let mut url = format!("http://127.0.0.1:{origin}");
        let middle = relay.map(|nginx| {
            // Use the same unbuffered loopback TLS relay for all three frontends.
            let (chain, key) = ca.as_ref().unwrap().issue("localhost");
            let pair = root.path().join("loopback.pem");
            fs::write(&pair, chain + &key).unwrap();
            let proxy = server(
                nginx,
                &[("localhost", &url)],
                Profile {
                    nginx_pair: Some(&pair),
                    ..Profile::default()
                },
            );
            url = format!("https://localhost:{}", proxy.port);
            proxy
        });
        let mut sites = vec![("localhost", url.as_str())];
        if profile == "multi" {
            sites.push(("foo", url.as_str()));
        }
        let proxy = server(
            target,
            &sites,
            Profile {
                profile,
                origin_ca: relay.map(|_| ca.as_ref().unwrap().root.as_path()),
                client_ca: if tls { ca.as_ref() } else { None },
                ..Profile::default()
            },
        );
        if !tls && let Some(ca) = ca.take() {
            assert!(ca.lock().orders.is_empty());
        }
        Self {
            proxy,
            origin,
            client_ca: ca,
            _relay: middle,
            _root: root,
        }
    }

    fn replay(&self, block: Tap<'_>) -> bool {
        let result = block.run(self.proxy.port, self.origin, self.client_ca.as_ref(), None);
        if let Some(ca) = &self.client_ca {
            assert!(ca.lock().orders.is_empty());
        }
        result
    }
}

// Some H3 assertions verify the exact octets of non-UTF8 field values.
// Preserve duplicates and echo bytes without decoding or merging them.
#[derive(Clone)]
struct Receipt {
    peer: SocketAddr,
    method: String,
    path: String,
    fields: Vec<(String, Vec<u8>)>,
}

impl Receipt {
    fn read(io: &mut BufReader<TcpStream>) -> io::Result<Self> {
        let mut first = String::new();
        io.read_line(&mut first)?;
        let mut parts = first.split_ascii_whitespace();
        let mut req = Self {
            peer: io.get_ref().peer_addr()?,
            method: parts.next().unwrap().into(),
            path: parts.next().unwrap().into(),
            fields: Vec::new(),
        };
        loop {
            let mut line = Vec::new();
            if io.read_until(b'\n', &mut line)? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            if line == b"\r\n" {
                return Ok(req);
            }
            let colon = line.iter().position(|&b| b == b':').unwrap();
            let name = std::str::from_utf8(&line[..colon])
                .unwrap()
                .to_ascii_lowercase();
            let value = line[colon + 1..].strip_suffix(b"\r\n").unwrap();
            let start = value
                .iter()
                .position(|b| !matches!(b, b' ' | b'\t'))
                .unwrap_or(value.len());
            req.fields.push((name, value[start..].to_vec()));
        }
    }

    fn all(&self, key: &str) -> Vec<&[u8]> {
        self.fields
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, v)| v.as_slice())
            .collect()
    }

    fn get(&self, key: &str) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, v)| v.as_slice())
    }
}

struct Backend {
    server: Server,
    seen: Arc<Mutex<Vec<Receipt>>>,
}

impl Backend {
    fn new(
        handle: impl Fn(&Receipt, &mut BufReader<TcpStream>) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let records = Arc::clone(&seen);
        let server = Server::new(move |sock| {
            sock.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
            let mut stream = BufReader::new(sock);
            while let Ok(bytes) = stream.fill_buf() {
                if bytes.is_empty() {
                    break;
                }
                let req = Receipt::read(&mut stream).unwrap();
                records.lock().unwrap().push(req.clone());
                handle(&req, &mut stream).unwrap();
                if req
                    .get("connection")
                    .is_some_and(|v| v.eq_ignore_ascii_case(b"close"))
                {
                    break;
                }
            }
        });
        Self { server, seen }
    }

    fn front(&self, target: &Target, profile: &str, tls: bool) -> Frontend {
        Frontend::new(target, self.server.port, profile, tls, None)
    }

    fn paths(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.clone())
            .collect()
    }
}

fn field(w: &mut impl Write, name: &str, value: &[u8]) -> io::Result<()> {
    write!(w, "{name}: ")?;
    w.write_all(value)?;
    w.write_all(b"\r\n")
}

fn echo(progress: Arc<Mutex<Vec<u8>>>, receipts: Arc<Mutex<Vec<Vec<u8>>>>) -> Backend {
    Backend::new(move |req, io| {
        let mut body = Vec::new();
        if req.get("transfer-encoding") == Some(b"chunked") {
            loop {
                let mut line = String::new();
                io.read_line(&mut line)?;
                let size = usize::from_str_radix(line.trim(), 16).unwrap();
                let mut data = vec![0; size];
                io.read_exact(&mut data)?;
                let mut crlf = [0; 2];
                io.read_exact(&mut crlf)?;
                assert_eq!(&crlf, b"\r\n");
                if size == 0 {
                    break;
                }
                body.extend_from_slice(&data);
                if req.path == "/preread" {
                    progress.lock().unwrap().extend_from_slice(&data);
                }
            }
        } else if let Some(length) = req.get("content-length") {
            let size = std::str::from_utf8(length).unwrap().parse().unwrap();
            body.resize(size, 0);
            io.read_exact(&mut body)?;
        }
        receipts.lock().unwrap().push(body.clone());
        // Send one complete reply. The proxy can retire a pipelined origin as
        // soon as it has read the fields used by a discard or internal redirect.
        let mut reply = Vec::new();
        let out = &mut reply;
        match req.path.as_str() {
            "/discard" => out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nTEST\n"),
            "/error_page" => {
                write!(
                    out,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n",
                    body.len() + 1
                )?;
                out.write_all(&body)?;
                out.write_all(b"\n")
            }
            _ => {
                out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n")?;
                if !body.is_empty() {
                    field(out, "X-Body", &body)?;
                }
                out.write_all(b"\r\nok")
            }
        }?;
        io.get_mut().write_all(&reply)
    })
}

fn chunk_progress(target: &Target) -> bool {
    // A stream-level control in addition to the original single-sysread assertions.
    let progress = Arc::default();
    let receipts = Arc::default();
    let app = echo(Arc::clone(&progress), Arc::clone(&receipts));
    let front = app.front(target, "", false);
    let mut client = tcp(front.proxy.port);
    client.write_all(b"GET /preread HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\n01234\r\n4\r\nmany\r\n").unwrap();
    wait(5, || *progress.lock().unwrap() == b"01234many");
    client
        .write_all(b"5\r\n56789\r\n4\r\nmany\r\n0\r\n\r\n")
        .unwrap();
    let response = read_response(&mut client);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ok");
    assert_eq!(*receipts.lock().unwrap(), [b"01234many56789many"]);
    true
}

fn bodies(
    target: &Target,
    file: &str,
    first: usize,
    last: usize,
    helper: usize,
    relay: Option<&Target>,
) -> bool {
    let small = b"0123456789".as_slice();
    let medium = small.repeat(128);
    let large = small.repeat(512);
    let pipeline = [
        small, &medium, &large, b"foobar", &medium, &large, small, b"foobar",
    ];
    let mut expected = vec![b"".as_slice(), small, &medium, &medium, small];
    expected.extend(pipeline);
    expected.extend(pipeline);
    if relay.is_none() {
        expected.push(small);
    }
    let receipts = Arc::default();
    let app = echo(Arc::default(), Arc::clone(&receipts));
    let front = Frontend::new(target, app.server.port, "", false, relay);
    let passed = front.replay(
        Tap::new(file, first, if relay.is_some() { 9 } else { 10 })
            .sections(&[(first, last), (helper, END)]),
    );
    assert_eq!(*receipts.lock().unwrap(), expected);
    passed
}

fn origin_headers(
    target: &Target,
    middle: &Target,
    file: &str,
    first: usize,
    count: usize,
    tls: bool,
) -> bool {
    let profile = if file == "proxy_duplicate_headers.t" {
        "framing"
    } else {
        ""
    };
    let front = Frontend::new(target, port(), profile, tls, None);
    front.replay(
        Tap::new(file, first, count)
            .backend(&middle.binary, if tls { 64 } else { 53 })
            .sections(&[(first, END)]),
    )
}

fn methods(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let body = format!("request_method={}", req.method);
        write!(
            io.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    });
    let passed = app
        .front(target, "methods", false)
        .replay(Tap::new("proxy_method.t", 74, 4));
    assert_eq!(
        app.paths(),
        ["/preserve", "/const", "/var?method=POST", "/parent/child"]
    );
    assert_eq!(
        app.seen
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["GET", "POST", "POST", "POST"]
    );
    passed
}

fn response_trailers(target: &Target) -> bool {
    let app = Backend::new(|_, io| {
        io.get_mut().write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X-Trailer, X-Another\r\n\r\n8\r\nSEE-THIS\r\n0\r\nX-Trailer: foo\r\nX-Another: bar\r\n\r\n")
    });
    let passed = app.front(target, "trailers", true).replay(
        Tap::new("proxy_trailers.t", 104, 13)
            .quic()
            .sections(&[(104, 156), (160, END)]),
    );
    assert_eq!(app.paths().len(), 4);
    passed
}

fn h3_flow(target: &Target) -> bool {
    let app = Origin::new(&"X".repeat(1024 * 1024));
    let front = Frontend::new(target, app.port, "h3_flow", true, None);
    let passed = front.replay(Tap::new("h3_proxy_max_temp_file_size.t", 97, 4).quic());
    assert_eq!(
        app.seen()
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["/1", "/off/1"]
    );
    passed
}

fn h3_cancel(target: &Target) -> bool {
    let observed = Arc::new(Mutex::new(None));
    let state = Arc::clone(&observed);
    let app = Backend::new(move |_, io| {
        let wire = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 80\r\nX-Pad: {}\r\n\r\n{}",
            "p".repeat(80),
            "SEE-THIS".repeat(10)
        );
        io.get_mut().write_all(&wire.as_bytes()[..100])?;
        io.get_ref()
            .set_read_timeout(Some(Duration::from_secs(1)))?;
        let cancelled = match io.read(&mut [0]) {
            Ok(0) => true,
            Ok(_) => false,
            Err(e) if e.kind() == ErrorKind::ConnectionReset => true,
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                let _ = io.get_mut().write_all(&wire.as_bytes()[100..]);
                false
            }
            Err(e) => return Err(e),
        };
        *state.lock().unwrap() = Some(cancelled);
        Ok(())
    });
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let access = root.path().join("access");
    let mut proxy = server(
        target,
        &[("localhost", &app.server.url)],
        Profile {
            client_ca: Some(&ca),
            profile: "h3_cancel",
            access: Some(&access),
            ..Profile::default()
        },
    );
    let passed = Tap::new("h3_proxy.t", 87, 1)
        .sections(&[(87, 100)])
        .quic()
        .run(proxy.port, app.server.port, Some(&ca), None);
    wait(3, || observed.lock().unwrap().is_some());
    proxy.stop();
    assert_eq!(app.paths(), ["/"]);
    let log = fs::read_to_string(proxy.node.as_ref().map_or(&access, |n| &n.log)).unwrap();
    let statuses: Vec<_> = if target.name == "nginx" {
        log.lines()
            .map(|s| {
                s.split_once("\" ")
                    .unwrap()
                    .1
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap()
            })
            .collect()
    } else {
        log.lines()
            .filter(|s| s.contains("\"status\""))
            .map(|s| {
                serde_json::from_str::<Value>(s).unwrap()["status"]
                    .as_u64()
                    .unwrap()
            })
            .collect()
    };
    println!(
        "frontend status {statuses:?}, origin cancelled {:?}",
        *observed.lock().unwrap()
    );
    passed && statuses == [499] && *observed.lock().unwrap() == Some(true)
}

fn real_ip(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let out = io.get_mut();
        out.write_all(b"HTTP/1.1 204 No Content\r\n")?;
        for value in req.all("x-forwarded-for") {
            field(out, "X-IP", value)?;
        }
        out.write_all(b"\r\n")
    });
    // Each block has different process-wide trust settings. Listener 8081 in
    // the original file also targets the frontend for these assertions.
    let mut passed = true;
    for (profile, count, sections) in [
        ("realip", 2, &[(85, 90), (123, 129)][..]),
        ("realip_custom", 1, &[(92, 97)]),
        ("nearest", 3, &[(99, 102), (106, 112), (133, 141)]),
        ("recursive", 2, &[(103, 104), (114, 121), (133, 141)]),
    ] {
        let front = app.front(target, profile, false);
        let addr = front.proxy.port;
        passed &= Tap::new("realip.t", sections[0].0, count)
            .sections(sections)
            .run(addr, addr, None, None);
    }
    assert_eq!(
        app.paths(),
        ["/", "/", "/custom", "/1", "/1", "/1", "/2", "/2"]
    );
    passed
}

fn socket_peer(target: &Target, profile: &str, file: &str, first: usize) -> bool {
    let app = Backend::new(|req, io| {
        let out = io.get_mut();
        if req.path == "/" {
            // Exercise an actual internal redirect on every proxy.
            return out.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        }
        out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n")?;
        for (input, output) in [("x-peer-ip", "X-Real-IP"), ("x-peer-port", "X-Real-Port")] {
            if let Some(value) = req.get(input) {
                field(out, output, value)?;
            }
        }
        out.write_all(b"\r\n")
    });
    let passed = app
        .front(target, profile, false)
        .replay(Tap::new(file, first, 4).sections(&[(first, END)]));
    assert_eq!(
        app.paths(),
        ["/1", "/", "/index.html", "/1", "/", "/index.html"]
    );
    passed
}

fn multi_fields(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let out = io.get_mut();
        out.write_all(b"HTTP/1.1 204 No Content\r\n")?;
        if let Some(cookie) = req.get("cookie").filter(|v| !v.is_empty()) {
            field(out, "X-Cookie", cookie)?;
        }
        for (_, name) in MULTI_FIELDS {
            if let Some(value) = req.get(&name.to_ascii_lowercase()) {
                field(out, name, value)?;
            }
        }
        for key in ["Foo", "Bar", "Bazz", "Qux"] {
            let name = format!("X-Cookie-{key}");
            if let Some(value) = req
                .get(&name.to_ascii_lowercase())
                .filter(|v| !v.is_empty())
            {
                field(out, &name, value)?;
            }
        }
        if req.path == "/u" {
            for pair in ["foo=1", "bar=2", "bazz=3"] {
                field(out, "Set-Cookie", pair.as_bytes())?;
            }
        }
        out.write_all(b"\r\n")
    });
    let passed = app.front(target, "multi", false).replay(
        Tap::new("http_headers_multi.t", 146, 39).sections(&[
            (146, 149),
            (153, 166),
            (171, 171),
            (177, 177),
            (182, 182),
            (186, 186),
            (198, 198),
            (206, 208),
            (224, 234),
            (243, 251),
            (255, 259),
            (263, 265),
            (273, 294),
            (298, 306),
        ]),
    );
    let mut expected = vec!["/", "/", "/", "/", "/", "/u"];
    expected.extend(["/v"; 9]);
    assert_eq!(app.paths(), expected);
    passed
}

fn upstream_cookie(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let out = io.get_mut();
        out.write_all(b"HTTP/1.1 204 No Content\r\n")?;
        match req.path.as_str() {
            "/mcomma" | "/msemicolon" => {
                let sep = if req.path == "/mcomma" { "," } else { ";" };
                for words in [["tc=one", "two", "three"], ["tc=four", "five", "six"]] {
                    field(out, "Set-Cookie", words.join(sep).as_bytes())?;
                }
            }
            _ => field(out, "Set-Cookie", req.get("x-test-cookie").unwrap())?,
        }
        out.write_all(b"\r\n")
    });
    let passed = app.front(target, "upstream_cookie", false).replay(Tap::new(
        "proxy_upstream_cookie.t",
        77,
        19,
    ));
    let mut paths = vec!["/"; 17];
    paths.extend(["/mcomma", "/msemicolon"]);
    assert_eq!(app.paths(), paths);
    passed
}

fn h3_fields(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let out = io.get_mut();
        out.write_all(b"HTTP/1.1 200 OK\r\n")?;
        field(out, "X-Path", req.path.as_bytes())?;
        for (key, echo) in [
            ("x-foo", "x-sent-foo"),
            ("x_foo", "x-sent-foo"),
            ("referer", "x-referer"),
        ] {
            if let Some(value) = req.get(key) {
                field(out, echo, value)?;
            }
        }
        match req.path.as_str() {
            "/cookie" | "/proxy/cookie" => {
                let prefix = if req.path == "/cookie" {
                    "x-cookie"
                } else {
                    "x-sent-cookie"
                };
                let cookies = req.all("cookie");
                field(out, prefix, cookies.first().copied().unwrap_or_default())?;
                field(
                    out,
                    &format!("{prefix}2"),
                    cookies.get(1).copied().unwrap_or_default(),
                )?;
                for key in ["a", "c"] {
                    let value = req.get(&format!("x-cookie-{key}")).unwrap_or_default();
                    field(out, &format!("{prefix}-{key}"), value)?;
                }
            }
            "/set-cookie" | "/proxy/set-cookie" => {
                out.write_all(b"Set-Cookie: a=b\r\nSet-Cookie: c=d\r\n")?
            }
            _ => {}
        }
        out.write_all(b"Content-Length: 0\r\n\r\n")
    });

    // Keep the client's original connection boundaries, replaying both
    // port-bearing assertions without the old TODO guard.
    type Block = (usize, usize, &'static [(usize, usize)]);
    let groups: &[(&str, &[Block])] = &[
        (
            "h3_fields",
            &[
                (1, 1, &[(150, 159)]),
                (9, 3, &[(242, 273)]),
                (16, 7, &[(326, 388)]),
                (23, 2, &[(393, 406)]),
                (31, 13, &[(493, 565)]),
                (55, 6, &[(718, 788)]),
                (
                    63,
                    13,
                    &[(824, 893), (900, 910), (916, 926), (933, 943), (949, 988)],
                ),
            ],
        ),
        ("h3_underscore", &[(61, 1, &[(792, 804)])]),
        ("h3_keep", &[(62, 1, &[(808, 820)])]),
    ];
    let mut passed = true;
    for &(profile, blocks) in groups {
        let front = app.front(target, profile, true);
        for &(start, count, sections) in blocks {
            println!("{} H3H-{start:02}", target.name);
            let mut ranges = vec![(146, 146)];
            ranges.extend_from_slice(sections);
            passed &= front.replay(
                Tap::new("h3_headers.t", 146, count)
                    .quic()
                    .sections(&ranges),
            );
        }
    }
    let seen = app.seen.lock().unwrap();
    assert!(seen.iter().all(|r| r.path != "/proxy2/"));
    let cookies = seen
        .iter()
        .filter(|r| matches!(r.path.as_str(), "/cookie" | "/proxy/cookie"))
        .map(|r| r.all("cookie"))
        .collect::<Vec<_>>();
    assert_eq!(
        cookies,
        [vec![b"a=b; c=d".as_slice()], vec![b"a=b; c=d".as_slice()]]
    );
    passed
}

fn qpack_static(target: &Target) -> bool {
    // NGINX 1.31.9#15. Force the exact static indices in the pinned client.
    let expected = [
        ("content-type", "text/html; charset=utf-8"),
        (
            "strict-transport-security",
            "max-age=31536000; includesubdomains",
        ),
        (
            "strict-transport-security",
            "max-age=31536000; includesubdomains; preload",
        ),
        ("x-xss-protection", "1; mode=block"),
        (
            "content-security-policy",
            "script-src 'none'; object-src 'none'; base-uri 'none'",
        ),
    ];
    let script = r#"
my $s = Test::Nginx::HTTP3->new();
for my $i (52, 57, 58, 62, 85) {
    my ($name, $value) = @{$s->{static_encode}[$i]};
    my $sid = $s->new_stream({ headers => [
        { name => ':method', value => 'GET', mode => 0 },
        { name => ':scheme', value => 'https', mode => 0 },
        { name => ':path', value => '/', mode => 0 },
        { name => ':authority', value => 'localhost', mode => 4 },
        { name => $name, value => $value, mode => 0 }]});
    my $frames = $s->read(all => [{ sid => $sid, fin => 1 }]);
    my ($frame) = grep { $_->{type} eq 'HEADERS' && $_->{sid} == $sid } @$frames;
    is($frame->{headers}{':status'}, 200, "static index $i");
}
"#;
    let app = Origin::new("OK");
    let front = Frontend::new(target, app.port, "h3_flow", true, None);
    let passed = front.replay(Tap::new("1.31.9#15", 1, 5).quic().supplemental(script));
    let seen = app.seen();
    assert_eq!(seen.len(), expected.len());
    for ((_, fields), (name, value)) in seen.iter().zip(expected) {
        let values = fields
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>();
        assert_eq!(values, [value], "{name}");
    }
    passed
}

fn access_log(target: &Target) -> bool {
    let app = Origin::new("OK");
    let mut front = Frontend::new(target, app.port, "", false, None);
    let passed = front.replay(Tap::new("access_log.t", 131, 0).sections(&[(131, 182), (185, 188)]));
    let seen = app.seen();
    assert_eq!(seen.len(), 39);
    front.proxy.stop();
    if let Some(node) = &front.proxy.node {
        let log = fs::read_to_string(&node.log).unwrap();
        let entries = log
            .lines()
            .filter(|s| s.contains("\"outcome\""))
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 39);
        for record in entries {
            assert_eq!(record["status"], 200);
            assert_eq!(record["outcome"], "complete");
            assert_eq!(record["sent"], 2);
        }
        assert!(!seen.iter().any(|(path, _)| log.contains(path)));
        assert!(!log.contains("logname") && !log.contains("logme"));
    }
    println!("39 origin receipts, original sink assertions not replayed");
    passed
}

fn keepalive(target: &Target) -> bool {
    let after = Arc::new(Mutex::new(None));
    let received = Arc::clone(&after);
    let app = Backend::new(move |req, io| {
        io.get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nSEE-THIS")?;
        if req.get("content-length") == Some(b"10") {
            let mut body = Vec::new();
            io.take(10).read_to_end(&mut body)?;
            *received.lock().unwrap() = Some(body);
        }
        Ok(())
    });
    let passed =
        app.front(target, "", false)
            .replay(Tap::new("proxy_request_buffering_keepalive.t", 78, 1));
    wait(7, || after.lock().unwrap().is_some());
    assert!(after.lock().unwrap().as_ref().unwrap().is_empty());
    assert_eq!(app.paths(), ["/t1", "/t1"]);
    let seen = app.seen.lock().unwrap();
    assert_ne!(seen[0].peer, seen[1].peer);
    passed
}

fn interception(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let out = io.get_mut();
        if req.path.starts_with("/auth") {
            out.write_all(b"HTTP/1.1 401 Unauthorized\r\n")?;
            if req.path != "/auth-none" {
                field(out, "WWW-Authenticate", b"foo")?;
            }
            if req.path == "/auth-multi" {
                field(out, "WWW-Authenticate", b"bar")?;
            }
            out.write_all(b"Content-Length: 0\r\nConnection: close\r\n\r\n")?;
        } else if req.path == "/500" {
            out.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 6\r\nConnection: close\r\n\r\norigin")?;
        } else {
            out.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 8\r\nConnection: close\r\n\r\nSEE-THIS",
            )?;
        }
        out.shutdown(Shutdown::Write)
    });
    let front = app.front(target, "text", false);
    let passed = front.replay(Tap::new("proxy_intercept_errors.t", 86, 4).sections(&[(86, END)]));
    assert_eq!(app.paths(), ["/", "/500", "/auth", "/auth-multi"]);
    for (path, expected) in [
        ("/auth-multi", &["foo", "bar"][..]),
        ("/auth", &["foo"]),
        ("/auth-none", &[]),
    ] {
        let resp = request(front.proxy.port, "localhost", path);
        assert_eq!(resp.status, 401);
        assert_eq!(resp.body, b"intercepted\n");
        assert_eq!(resp.all("www-authenticate"), expected, "{path}");
    }
    passed
}

fn keepalive_shutdown(target: &Target) -> bool {
    // Delay the second HEAD at one shared origin in place of limit_req.
    let second = std::sync::atomic::AtomicBool::new(false);
    let app = Backend::new(move |req, io| {
        assert_eq!(req.method, "HEAD");
        if second.swap(true, std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
        }
        io.get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n")
    });
    let mut front = app.front(target, "", false);
    let passed = Tap::new("http_keepalive_shutdown.t", 60, 1)
        .raw()
        .sections(&[(60, END)])
        .run(front.proxy.port, front.origin, None, Some(&mut front.proxy));
    assert_eq!(app.paths(), ["/test.html", "/test.html"]);
    passed
}

fn request_uri(target: &Target) -> bool {
    let app = Backend::new(|req, io| {
        let (path, args) = req.path.split_once('?').unwrap_or((&req.path, ""));
        write!(
            io.get_mut(),
            "HTTP/1.1 204 No Content\r\nX-URI: x {path} x\r\nX-Args: y {args} y\r\nX-Request-URI: z {} z\r\n\r\n",
            req.path
        )
    });
    app.front(target, "uri", false)
        .replay(Tap::new("http_uri.t", 55, 19).raw())
}

fn h2_error(target: &Target) -> bool {
    let mut front = Frontend::new(target, port(), "reset", true, None);
    let result = Tap::new("h2_error_page.t", 64, 2).run(
        front.proxy.port,
        front.origin,
        front.client_ca.as_ref(),
        Some(&mut front.proxy),
    );
    assert!(front.client_ca.as_ref().unwrap().lock().orders.is_empty());
    result
}

fn h2_interrupt(target: &Target, file: &str, first: usize, redirect: bool) -> bool {
    let uploads = Arc::new(Mutex::new(BTreeMap::new()));
    let incoming = Arc::clone(&uploads);
    let app = Backend::new(move |req, io| {
        io.get_ref()
            .set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut body = Vec::new();
        if req.path == "/abort" {
            io.take(1).read_to_end(&mut body)?;
        } else {
            let code = if req.path == "/good" {
                "200 OK"
            } else {
                "502 Bad Gateway"
            };
            write!(
                io.get_mut(),
                "HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )?;
            // Half-close first. Unread upload bytes could reset the connection.
            io.get_mut().shutdown(Shutdown::Write)?;
            io.take(4096).read_to_end(&mut body)?;
        }
        incoming.lock().unwrap().insert(req.path.clone(), body);
        Ok(())
    });
    let front = app.front(target, if redirect { "fetch" } else { "" }, true);
    let passed = front.replay(Tap::new(file, first, 1));
    let paths = app.paths();
    if redirect {
        assert_eq!(paths, ["/", "/good"]);
        wait(5, || uploads.lock().unwrap().len() == 2);
        let uploads = uploads.lock().unwrap();
        assert!(uploads["/good"].is_empty());
        assert!(!uploads["/"].windows(4).any(|s| s == b"THIS"));
    } else if !paths.is_empty() {
        wait(3, || uploads.lock().unwrap().contains_key("/abort"));
        assert!(uploads.lock().unwrap()["/abort"].is_empty());
    }
    passed
}

#[test]
#[ignore = "requires pinned nginx-tests, Perl modules, NGINX with realip and HTTP/3, and Caddy"]
fn nginx_suite() {
    replay::verify_modules();
    let targets = comparisons();
    let nginx = targets.iter().find(|t| t.name == "nginx").unwrap();
    let filter = env::var("NGINX_REPLAY_TARGET").ok();
    let selected = env::var("NGINX_REPLAY_CASE").ok();
    let mut failures = Vec::new();
    let mut tried = 0;
    for target in &targets {
        if filter.as_deref().is_some_and(|name| name != target.name) {
            continue;
        }
        let mut check = |label: &str, run: &dyn Fn() -> bool| {
            if selected.as_deref().is_some_and(|choice| choice != label) {
                return;
            }
            println!("{} {label}", target.name);
            tried += 1;
            let result = catch_unwind(std::panic::AssertUnwindSafe(run));
            if !matches!(result, Ok(true)) {
                failures.push(format!("{} {label}", target.name));
            }
        };
        for (file, start, count, tls) in [
            ("proxy_connection_headers.t", 71, 5, true),
            ("proxy_duplicate_headers.t", 58, 9, false),
        ] {
            check(file, &|| {
                origin_headers(target, nginx, file, start, count, tls)
            });
        }
        check("methods", &|| methods(target));
        for (file, profile, daemon, count, ranges) in [
            (
                "proxy_chunked.t",
                "chunked",
                67,
                2,
                &[(72, 73), (78, END)][..],
            ),
            ("proxy_chunked_extra.t", "extra_chunks", 57, 1, &[(62, END)]),
            ("proxy_websocket.t", "websocket", 66, 26, &[(76, END)]),
            (
                "proxy_unfinished.t",
                "unfinished",
                92,
                12,
                &[(108, 137), (157, END)],
            ),
            (
                "proxy_extra_data.t",
                "extra_data",
                72,
                14,
                &[(77, 99), (117, END)],
            ),
            // Keep the upstream assertion, including the one marked TODO.
            // Omit the exemption so losing the prefix fails the comparison.
            (
                "proxy_noclose.t",
                "noclose",
                71,
                4,
                &[(76, 78), (84, 84), (90, END)],
            ),
        ] {
            check(file, &|| {
                Frontend::new(target, port(), profile, false, None).replay(
                    Tap::new(file, ranges[0].0, count)
                        .backend(&nginx.binary, daemon)
                        .raw()
                        .sections(ranges),
                )
            });
        }
        check("proxy_upgrade.t", &|| {
            let mut front = Frontend::new(target, port(), "upgrade", false, None);
            Tap::new("proxy_upgrade.t", 81, 29)
                .backend(&nginx.binary, 71)
                .raw()
                .sections(&[(81, 136), (146, END)])
                .run(front.proxy.port, front.origin, None, Some(&mut front.proxy))
        });
        check("proxy_keepalive.t", &|| {
            let mut front = Frontend::new(target, port(), "reuse", false, None);
            Tap::new("proxy_keepalive.t", 90, 37)
                .backend(&nginx.binary, 74)
                .raw()
                .sections(&[(90, 175), (202, 205), (209, END)])
                .run(front.proxy.port, front.origin, None, Some(&mut front.proxy))
        });
        check("response_trailers", &|| response_trailers(target));
        check("http_uri.t", &|| request_uri(target));
        check("http_keepalive_shutdown.t", &|| keepalive_shutdown(target));
        check("worker_shutdown_timeout_proxy_upgrade.t", &|| {
            let mut front = Frontend::new(target, port(), "upgrade_reload", false, None);
            Tap::new("worker_shutdown_timeout_proxy_upgrade.t", 61, 2)
                .backend(&nginx.binary, 56)
                .raw()
                .run(front.proxy.port, front.origin, None, Some(&mut front.proxy))
        });
        check("h3_flow", &|| h3_flow(target));
        check("h3_cancel", &|| h3_cancel(target));
        check("qpack_static", &|| qpack_static(target));
        check("h3_fields", &|| h3_fields(target));
        check("upstream_cookie", &|| upstream_cookie(target));
        check("multi_fields", &|| multi_fields(target));
        check("real_ip", &|| real_ip(target));
        check("realip_remote_addr.t", &|| {
            socket_peer(target, "peer_addr", "realip_remote_addr.t", 67)
        });
        check("realip_remote_port.t", &|| {
            socket_peer(target, "peer_port", "realip_remote_port.t", 65)
        });
        check("access_log", &|| access_log(target));
        check("keepalive", &|| keepalive(target));
        check("interception", &|| interception(target));
        check("h2_error", &|| h2_error(target));
        check("chunk_progress", &|| chunk_progress(target));
        for (file, first, last, helper, start, count, relay) in [
            ("proxy_request_buffering.t", 95, 126, 158, 130, 8, None),
            (
                "proxy_request_buffering_chunked.t",
                96,
                127,
                177,
                131,
                12,
                None,
            ),
            (
                "proxy_request_buffering_ssl.t",
                120,
                146,
                179,
                150,
                9,
                Some(nginx),
            ),
        ] {
            check(&format!("bodies {file}"), &|| {
                bodies(target, file, first, last, helper, relay)
            });
            check(&format!("interactive {file}"), &|| {
                Frontend::new(target, port(), "", false, relay).replay(Tap::new(file, start, count))
            });
        }
        let h2 = "h2_proxy_request_buffering.t";
        check("h2_upload", &|| {
            Frontend::new(target, port(), "", true, None)
                .replay(Tap::new(h2, 76, 48).sections(&[(76, 162), (180, END)]))
        });
        check("h2_abort", &|| h2_interrupt(target, h2, 167, false));
        check("h2_redirect", &|| {
            h2_interrupt(target, "h2_proxy_request_buffering_redirect.t", 79, true)
        });
        check("h2_upload_ssl", &|| {
            Frontend::new(target, port(), "", true, Some(nginx)).replay(Tap::new(
                "h2_proxy_request_buffering_ssl.t",
                109,
                40,
            ))
        });
    }
    assert!(
        tried > 0,
        "no replay matched target {filter:?} and case {selected:?}"
    );
    assert!(
        failures.is_empty(),
        "{} of {tried} comparisons failed: {failures:?}",
        failures.len()
    );
}
