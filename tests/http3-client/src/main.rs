//! Independent peer for the HTTP/3 contract. Stdio barriers let the test drive
//! its real CLI and upstreams without giving this process any service access.
use quiche::h3::{self, Event, Header, NameValue};
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

fn checkpoint(step: &str) {
    println!("{step}");
    io::stdout().flush().unwrap();
    let mut ack = [0];
    io::stdin().read_exact(&mut ack).unwrap();
    assert_eq!(ack, *b"+");
}

#[derive(Default)]
struct Reply {
    headers: Vec<Header>,
    trailers: Vec<Header>,
    body: Vec<u8>,
    finished: bool,
    reset: Option<u64>,
}

impl Reply {
    fn status(&self, expected: &[u8]) {
        assert_eq!(
            self.headers
                .iter()
                .find(|h| h.name() == b":status")
                .unwrap()
                .value(),
            expected
        );
    }
}

struct Transport {
    socket: UdpSocket,
    conn: quiche::Connection,
}

impl Transport {
    fn flush(&mut self) {
        let mut packet = [0; 1350];
        loop {
            match self.conn.send(&mut packet) {
                Ok((size, _)) => assert_eq!(self.socket.send(&packet[..size]).unwrap(), size),
                Err(quiche::Error::Done) => break,
                Err(e) => panic!("QUIC send: {e:?}"),
            }
        }
    }

    fn receive(&mut self, deadline: Instant) {
        self.flush();
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "QUIC deadline expired");
        assert!(
            !self.conn.is_closed(),
            "QUIC peer closed: {:?}",
            self.conn.peer_error()
        );
        let timeout = self.conn.timeout().unwrap_or(remaining).min(remaining);
        if timeout.is_zero() {
            self.conn.on_timeout();
            return;
        }
        self.socket.set_read_timeout(Some(timeout)).unwrap();
        let mut packet = [0; 65535];
        match self.socket.recv(&mut packet) {
            Ok(size) => {
                let info = quiche::RecvInfo {
                    from: self.socket.peer_addr().unwrap(),
                    to: self.socket.local_addr().unwrap(),
                };
                self.conn.recv(&mut packet[..size], info).unwrap();
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                self.conn.on_timeout();
            }
            Err(e) => panic!("UDP receive: {e}"),
        }
    }
}

struct Client {
    io: Transport,
    http: h3::Connection,
    replies: HashMap<u64, Reply>,
}

impl Client {
    fn connect(port: u16, ca: &str) -> Self {
        let mut config = quiche::Config::new(quiche::PROTOCOL_VERSION).unwrap();
        config
            .set_application_protos(h3::APPLICATION_PROTOCOL)
            .unwrap();
        config.verify_peer(true);
        config.load_verify_locations_from_file(ca).unwrap();
        config.set_max_idle_timeout(8000);
        config.set_initial_max_data(1 << 20);
        config.set_initial_max_stream_data_bidi_local(1 << 16);
        config.set_initial_max_stream_data_uni(1 << 16);
        config.set_initial_max_streams_uni(3);
        config.set_max_send_udp_payload_size(1350);
        config.set_disable_active_migration(true);
        config.grease(false);

        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let mut id = [0; quiche::MAX_CONN_ID_LEN];
        std::fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut id)
            .unwrap();
        let conn = quiche::connect(
            Some("a.test"),
            &quiche::ConnectionId::from_ref(&id),
            socket.local_addr().unwrap(),
            socket.peer_addr().unwrap(),
            &mut config,
        )
        .unwrap();
        let mut io = Transport { conn, socket };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !io.conn.is_established() {
            io.receive(deadline);
        }
        assert_eq!(io.conn.application_proto(), b"h3");
        let http =
            h3::Connection::with_transport(&mut io.conn, &h3::Config::new().unwrap()).unwrap();
        Self {
            io,
            http,
            replies: HashMap::new(),
        }
    }

    fn start(&mut self, host: &str, path: &str, fields: &[Header], upload: bool) -> u64 {
        let mut headers = vec![
            Header::new(b":method", if upload { b"POST" } else { b"GET" }),
            Header::new(b":scheme", b"https"),
            Header::new(b":authority", host.as_bytes()),
            Header::new(b":path", path.as_bytes()),
        ];
        headers.extend_from_slice(fields);
        let id = self
            .http
            .send_request(&mut self.io.conn, &headers, !upload)
            .unwrap();
        self.replies.insert(id, Reply::default());
        self.io.flush();
        id
    }

    fn get(&mut self, path: &str) -> u64 {
        self.start("a.test", path, &[], false)
    }

    // Consume all readable streams, including responses that finish out of order.
    fn pump(&mut self, deadline: Instant) {
        self.io.receive(deadline);
        loop {
            let (id, event) = match self.http.poll(&mut self.io.conn) {
                Ok((_, Event::GoAway)) => continue,
                Ok(event) => event,
                Err(h3::Error::Done) => break,
                Err(e) => panic!("HTTP/3 poll: {e:?}"),
            };
            let reply = self.replies.get_mut(&id).unwrap();
            match event {
                Event::Headers { list, .. } if reply.headers.is_empty() => reply.headers = list,
                Event::Headers { list, .. } => reply.trailers.extend(list),
                Event::Data => {
                    let mut buf = [0; 16384];
                    loop {
                        match self.http.recv_body(&mut self.io.conn, id, &mut buf) {
                            Ok(size) => reply.body.extend_from_slice(&buf[..size]),
                            Err(h3::Error::Done) => break,
                            Err(e) => panic!("stream {id} data: {e:?}"),
                        }
                    }
                }
                Event::Finished => reply.finished = true,
                Event::Reset(code) => reply.reset = Some(code),
                other => panic!("unexpected event: {other:?}"),
            }
        }
        self.io.flush();
    }

    fn read(&mut self, id: u64) -> Reply {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.replies[&id].finished {
            assert_eq!(self.replies[&id].reset, None);
            self.pump(deadline);
        }
        self.replies.remove(&id).unwrap()
    }

    fn open_stream(&mut self) -> u64 {
        let id = self.get("/stream");
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.replies[&id].body.len() < 9 {
            self.pump(deadline);
        }
        let reply = self.replies.get_mut(&id).unwrap();
        assert!(!reply.finished);
        assert_eq!(reply.body, b"data: 1\n\n");
        reply.body.clear();
        id
    }

    fn cancel(&mut self, id: u64) {
        // quiche makes the read side inaccessible after STOP_SENDING. Check
        // the reset counter and the specific stream's terminal state together.
        let resets = self.io.conn.stats().reset_stream_count_remote;
        self.io
            .conn
            .stream_shutdown(id, quiche::Shutdown::Read, 0x10c)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.io.conn.stats().reset_stream_count_remote == resets
            || !self.io.conn.stream_finished(id)
        {
            self.pump(deadline);
        }
        self.replies.remove(&id);
    }

    fn check_translation(&mut self) {
        let id = self.get("/trail");
        let resp = self.read(id);
        resp.status(b"200");
        assert_eq!(resp.body, b"abc");
        assert!(resp.trailers.contains(&Header::new(b"x-end", b"done")));
        assert!(
            !resp
                .headers
                .iter()
                .chain(&resp.trailers)
                .any(|h| h.name() == b"x-hop")
        );
        let cookies: Vec<_> = resp
            .headers
            .iter()
            .filter(|h| h.name() == b"set-cookie")
            .map(NameValue::value)
            .collect();
        assert_eq!(cookies, [b"a=1", b"b=2"]);

        let id = self.start(
            "a.test",
            "/cookie",
            &[
                Header::new(b"cookie", b"a=b"),
                Header::new(b"cookie", b"c=d"),
            ],
            false,
        );
        assert_eq!(self.read(id).body, b"original");
        let id = self.start("b.test", "/", &[], false);
        self.read(id).status(b"421");
        for field in [
            Header::new(b"te", b"gzip"),
            Header::new(b"content-length", b"invalid"),
        ] {
            let bad = self.start("a.test", "/invalid", &[field], false);
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.replies[&bad].reset.is_none() {
                self.pump(deadline);
                assert!(self.replies[&bad].headers.is_empty());
            }
            assert_eq!(self.replies.remove(&bad).unwrap().reset, Some(0x10e));
        }

        let upload = self.start(
            "a.test",
            "/trail",
            &[Header::new(b"trailer", b"x-end")],
            true,
        );
        assert_eq!(
            self.http
                .send_body(&mut self.io.conn, upload, b"abc", false)
                .unwrap(),
            3
        );
        self.http
            .send_additional_headers(
                &mut self.io.conn,
                upload,
                &[Header::new(b"x-end", b"yes")],
                true,
                true,
            )
            .unwrap();
        assert_eq!(self.read(upload).body, b"seen");
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let port = args.next().unwrap().parse().unwrap();
    let ca = args.next().unwrap();
    let mut client = Client::connect(port, &ca);
    client.check_translation();
    let retained = client.open_stream();
    let cancelled = client.open_stream();
    client.cancel(cancelled);
    checkpoint("switch");

    let ids: Vec<_> = (0..16).map(|_| client.get("/")).collect();
    for id in ids {
        assert_eq!(client.read(id).body, b"new");
    }
    checkpoint("large");
    let expected = (0..=255u8).collect::<Vec<_>>().repeat(4096);
    for _ in 0..2 {
        let id = client.get("/large");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(client.read(id).body, expected);
    }
    checkpoint("resume");
    assert_eq!(client.read(retained).body, b"original");
    checkpoint("recreate");
    let id = client.get("/");
    client.read(id).status(b"421");
    client.io.conn.close(true, 0x100, b"done").unwrap();
    client.io.flush();
    drop(client);

    checkpoint("restart");
    let mut client = Client::connect(port, &ca);
    let id = client.get("/");
    assert_eq!(client.read(id).body, b"original");
    let id = client.open_stream();
    checkpoint("drain");
    assert_eq!(client.read(id).body, b"original");
}
