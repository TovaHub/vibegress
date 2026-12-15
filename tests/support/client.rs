//! Loopback clients for inspecting the service from outside the process.
use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    pki_types::{CertificateDer, pem::PemObject},
};
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::net::TcpSocket;

pub fn websocket_request(host: &str, path: &str) -> Vec<u8> {
    // RFC 6455 example nonce, paired with the half-close fixture's accept value.
    let nonce = STANDARD.encode(b"the sample nonce");
    format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {nonce}\r\n\r\n"
    )
    .into_bytes()
}

pub fn port() -> u16 {
    // The child binds after the probe and must reuse the port across restarts.
    // Stay below the default ephemeral ranges so outgoing clients and port-zero
    // fixtures cannot take a listener's address during that gap.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for _ in 0..20_000 {
        let index = std::process::id()
            .wrapping_mul(101)
            .wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed));
        let port = 10_000 + (index % 20_000) as u16;
        let address = ("127.0.0.1", port);
        if TcpListener::bind(address).is_ok() && UdpSocket::bind(address).is_ok() {
            return port;
        }
    }
    panic!("no available loopback port")
}

pub fn offline_origin() -> (Option<TcpSocket>, u16) {
    // Linux can hold a non-listening port for a deterministic refusal. On Darwin
    // that can cause a timeout, so release it before making the connection.
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = socket.local_addr().unwrap().port();
    (cfg!(target_os = "linux").then_some(socket), port)
}

fn connect(port: u16) -> io::Result<TcpStream> {
    let timeout = Duration::from_secs(5);
    let stream = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), timeout)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}
pub fn tcp(port: u16) -> TcpStream {
    connect(port).unwrap()
}

pub type Tls = StreamOwned<ClientConnection, TcpStream>;

pub fn tls_config(ca: &Path, h2: bool) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(ca).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![if h2 {
        b"h2".to_vec()
    } else {
        b"http/1.1".to_vec()
    }];
    config
}
pub fn tls_connect(port: u16, host: &str, ca: &Path, h2: bool) -> io::Result<Tls> {
    let config = tls_config(ca, h2);
    let mut client =
        ClientConnection::new(Arc::new(config), host.to_owned().try_into().unwrap()).unwrap();
    let mut socket = connect(port)?;
    client.complete_io(&mut socket)?;
    if h2 && client.alpn_protocol() != Some(b"h2") {
        return Err(io::Error::other("HTTP/2 not negotiated"));
    }
    Ok(StreamOwned::new(client, socket))
}
pub fn wire(port: u16, data: impl AsRef<[u8]>) -> Vec<u8> {
    let mut socket = tcp(port);
    socket.write_all(data.as_ref()).unwrap();
    let mut out = vec![];
    socket.read_to_end(&mut out).unwrap();
    out
}
pub fn request(port: u16, host: &str, path: &str) -> Response {
    let mut stream = tcp(port);
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    read_response(&mut stream)
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}
impl Response {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
    pub fn all(&self, key: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

// Stop exactly on the delimiter. Several tests pause mid-message or exchange
// upgraded frames on the same socket immediately after these bytes.
fn through(reader: &mut impl Read, end: &[u8]) -> String {
    let mut data = Vec::new();
    while !data.ends_with(end) {
        let mut b = [0];
        if reader.read(&mut b).unwrap() == 0 {
            assert!(data.is_empty(), "incomplete head");
            break;
        }
        data.push(b[0]);
        assert!(data.len() <= 131072, "oversized fixture header");
    }
    String::from_utf8(data).unwrap()
}
pub fn read_head(reader: &mut impl Read) -> String {
    through(reader, b"\r\n\r\n")
}

pub fn read_body(head: &str, reader: &mut impl Read) -> Vec<u8> {
    let mut data = Vec::new();
    let field = |name: &str| {
        head.lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    if field("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        loop {
            let line = through(reader, b"\r\n");
            let n = usize::from_str_radix(line.split(';').next().unwrap().trim(), 16).unwrap();
            if n == 0 {
                loop {
                    let trailer = through(reader, b"\r\n");
                    assert!(!trailer.is_empty(), "truncated chunk trailers");
                    if trailer == "\r\n" {
                        return data;
                    }
                }
            }
            let offset = data.len();
            data.resize(offset + n, 0);
            reader.read_exact(&mut data[offset..]).unwrap();
            assert_eq!(through(reader, b"\r\n"), "\r\n");
        }
    } else if let Some(value) = field("content-length") {
        data.resize(value.parse().unwrap(), 0);
        reader.read_exact(&mut data).unwrap();
    } else {
        reader.read_to_end(&mut data).unwrap();
    }
    data
}
pub fn response_from_head(head: &str, reader: &mut impl Read) -> Response {
    let mut fields = [httparse::EMPTY_HEADER; 128];
    let mut response = httparse::Response::new(&mut fields);
    assert!(
        response.parse(head.as_bytes()).unwrap().is_complete(),
        "incomplete response: {head:?}"
    );
    let status = response.code.unwrap();
    let headers = response
        .headers
        .iter()
        .map(|h| {
            (
                h.name.to_ascii_lowercase(),
                String::from_utf8(h.value.to_vec()).unwrap(),
            )
        })
        .collect();
    let body = if matches!(status, 100..=199 | 204 | 304) {
        vec![]
    } else {
        read_body(head, reader)
    };
    Response {
        status,
        headers,
        body,
    }
}
pub fn read_response(reader: &mut impl Read) -> Response {
    let head = read_head(reader);
    response_from_head(&head, reader)
}
