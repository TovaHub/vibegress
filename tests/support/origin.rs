//! Loopback peers for observing real upstream traffic, including raw frames
//! and deliberately incomplete responses.

use super::read_head;
use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub struct Server {
    pub port: u16,
    pub url: String,
    addr: SocketAddr,
    stopping: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl Server {
    pub fn new(handler: impl Fn(TcpStream) + Send + Sync + 'static) -> Self {
        Self::bind("127.0.0.1", 0, handler)
    }

    pub fn bind(ip: &str, port: u16, handler: impl Fn(TcpStream) + Send + Sync + 'static) -> Self {
        let ip = ip.parse::<IpAddr>().unwrap();
        assert!(ip.is_loopback());
        let socket = TcpListener::bind((ip, port)).unwrap();
        let addr = socket.local_addr().unwrap();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let listener = thread::spawn(move || {
            thread::scope(|scope| {
                let mut peers: Vec<Weak<TcpStream>> = Vec::new();
                for incoming in socket.incoming() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let stream = match incoming {
                        Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => continue,
                        other => other.unwrap(),
                    };
                    let timeout = Some(Duration::from_secs(15));
                    stream.set_read_timeout(timeout).unwrap();
                    stream.set_write_timeout(timeout).unwrap();
                    stream.set_nodelay(true).unwrap();

                    // Interrupt workers blocked on keep-alive reads at teardown.
                    // Only the worker keeps a strong reference, so a finished
                    // handler always closes the connection immediately.
                    let handle = Arc::new(stream.try_clone().unwrap());
                    peers.retain(|peer| peer.strong_count() != 0);
                    peers.push(Arc::downgrade(&handle));
                    let handler = &handler;
                    scope.spawn(move || {
                        handler(stream);
                        drop(handle);
                    });
                }
                for peer in peers.iter().filter_map(Weak::upgrade) {
                    let _ = peer.shutdown(Shutdown::Both);
                }
            });
        });
        Self {
            port: addr.port(),
            url: format!("http://{addr}"),
            addr,
            stopping,
            listener: Some(listener),
        }
    }

    pub fn stop(&mut self) {
        if let Some(listener) = self.listener.take() {
            self.stopping.store(true, Ordering::Release);
            // Wake accept without polling between connections.
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
            if let Err(failure) = listener.join()
                && !thread::panicking()
            {
                std::panic::resume_unwind(failure);
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

type Fields = Vec<(String, String)>;

pub fn parse_request(head: &str) -> (&str, &str, Fields) {
    let mut lines = head.lines();
    let mut request = lines.next().unwrap().split_ascii_whitespace();
    let method = request.next().unwrap();
    let path = request.next().unwrap();
    let fields = lines
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect();
    (method, path, fields)
}

#[derive(Default)]
struct State {
    seen: Mutex<Vec<(String, Fields)>>,
    upload: Mutex<Vec<String>>,
    body: Mutex<Arc<[u8]>>,
    resumed: Mutex<bool>,
    signal: Condvar,
}

pub struct Origin {
    pub port: u16,
    pub url: String,
    pub body: Vec<u8>,
    state: Arc<State>,
    _server: Server,
}

impl Origin {
    pub fn new(label: &str) -> Self {
        Self::bind(label, "127.0.0.1", 0)
    }

    pub fn bind(label: &str, ip: &str, port: u16) -> Self {
        let state = Arc::new(State {
            body: Mutex::new(Arc::from(label.as_bytes())),
            ..State::default()
        });
        let app = state.clone();
        let server = Server::bind(ip, port, move |socket| {
            // A client can abort at any byte boundary.
            let _ = app.serve(socket);
        });
        Self {
            port: server.port,
            url: server.url.clone(),
            body: label.as_bytes().to_vec(),
            state,
            _server: server,
        }
    }

    pub fn seen(&self) -> Vec<(String, Fields)> {
        self.state.seen.lock().unwrap().clone()
    }

    pub fn clear_seen(&self) {
        self.state.seen.lock().unwrap().clear();
    }

    pub fn upload(&self) -> Vec<String> {
        self.state.upload.lock().unwrap().clone()
    }

    pub fn set_body(&mut self, body: impl Into<Vec<u8>>) {
        self.body = body.into();
        *self.state.body.lock().unwrap() = Arc::from(self.body.as_slice());
    }

    pub fn pause(&self) {
        *self.state.resumed.lock().unwrap() = false;
    }

    pub fn resume(&self) {
        *self.state.resumed.lock().unwrap() = true;
        self.state.signal.notify_all();
    }
}

impl Drop for Origin {
    fn drop(&mut self) {
        self.resume();
    }
}

impl State {
    fn serve(&self, socket: TcpStream) -> io::Result<()> {
        // Keep the origin alive beyond the proxy's idle pool timeout.
        socket.set_read_timeout(Some(Duration::from_secs(65)))?;
        let mut io = BufReader::new(socket);
        while !io.fill_buf()?.is_empty() {
            let head = read_head(&mut io);
            let (method, path, fields) = parse_request(&head);
            let header = |key| {
                fields
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.as_str())
            };
            let expect = header("expect").is_some_and(|s| s.eq_ignore_ascii_case("100-continue"));
            let close = header("connection").is_some_and(|s| s.eq_ignore_ascii_case("close"));
            let size = header("content-length").and_then(|s| s.parse().ok());
            let key = header("sec-websocket-key").map(str::to_owned);
            self.seen.lock().unwrap().push((path.to_owned(), fields));

            let out = io.get_mut();
            if expect {
                out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            }
            let body = self.body.lock().unwrap().clone();
            match (method, path) {
                ("POST", _) => return self.post(io, path, size),
                (_, "/stream") => self.stream(out, &body)?,
                (_, "/upgrade") => return websocket(io, &key.unwrap()),
                (_, "/trail") => {
                    return out.write_all(
                        b"HTTP/1.1 200 OK\r\nConnection: close, X-Hop\r\nX-Hop: remove\r\n\
                          Set-Cookie: a=1\r\nSet-Cookie: b=2\r\nTrailer: X-End\r\n\
                          Transfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\nX-End: done\r\n\r\n",
                    );
                }
                (_, "/cut") => {
                    return out.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nsmall");
                }
                (_, "/empty") => {
                    out.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")?;
                }
                _ => {
                    write!(
                        out,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    )?;
                    if method != "HEAD" {
                        out.write_all(&body)?;
                    }
                }
            }
            if close {
                break;
            }
        }
        Ok(())
    }

    fn stream(&self, out: &mut TcpStream, body: &[u8]) -> io::Result<()> {
        write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
             Content-Length: {}\r\n\r\ndata: 1\n\n",
            body.len() + 9
        )?;
        let timeout = self
            .signal
            .wait_timeout_while(
                self.resumed.lock().unwrap(),
                Duration::from_secs(25),
                |resumed| !*resumed,
            )
            .unwrap()
            .1;
        assert!(!timeout.timed_out(), "stream was never resumed");
        out.write_all(body)
    }

    fn post(&self, mut io: BufReader<TcpStream>, path: &str, size: Option<u64>) -> io::Result<()> {
        match path {
            "/early" => {
                io.read_exact(&mut [0])?;
                io.get_mut()
                    .write_all(b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 5\r\n\r\nearly")
            }
            "/trail" => {
                let mut upload = Vec::new();
                for line in (&mut io).lines() {
                    let line = line?;
                    if line.is_empty() {
                        break;
                    }
                    upload.push(line.trim().to_ascii_lowercase());
                }
                *self.upload.lock().unwrap() = upload;
                // This handler consumes the connection after the trailer block.
                io.get_mut().write_all(
                    b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\nseen",
                )
            }
            _ => {
                // Consume the upload, then lose the reply.
                io::copy(&mut io.take(size.unwrap()), &mut io::sink())?;
                Ok(())
            }
        }
    }
}

fn websocket(mut io: BufReader<TcpStream>, key: &str) -> io::Result<()> {
    let nonce = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let hash = digest(&SHA1_FOR_LEGACY_USE_ONLY, nonce.as_bytes());
    let accept = STANDARD.encode(hash.as_ref());
    write!(
        io.get_mut(),
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    )?;
    io.get_mut().write_all(b"\x81\x01a")?;
    let mut packet = [0; 7];
    while io.read_exact(&mut packet).is_ok() {
        io.get_mut().write_all(&[129, 1, packet[2] ^ packet[6]])?;
    }
    Ok(())
}
