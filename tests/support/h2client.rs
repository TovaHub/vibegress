//! Small wire fixture for literal HTTP/2 frame boundaries, including resets.
//! These test messages fit in the initial flow-control windows and never
//! require a continuation frame. HPACK state is shared across all streams.

use super::{Response, Tls};
use httlib_hpack::{Decoder, Encoder};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
};

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;

const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;

type Fields = Vec<(String, String)>;

#[derive(Default)]
struct Stream {
    status: Option<u16>,
    headers: Fields,
    trailers: Fields,
    data: Vec<u8>,
    reset: Option<u32>,
    ended: bool,
}

pub struct H2 {
    socket: Tls,
    decoder: Decoder<'static>,
    streams: BTreeMap<u32, Stream>,
    next: u32,
    pub limit: usize,
}

fn frame(out: &mut Vec<u8>, kind: u8, flags: u8, id: u32, payload: &[u8]) {
    assert!(payload.len() <= 16384);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(payload);
}

impl H2 {
    pub fn new(mut socket: Tls) -> Self {
        assert_eq!(socket.conn.alpn_protocol(), Some(b"h2".as_slice()));
        let mut preface = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        frame(&mut preface, SETTINGS, 0, 0, &[]);
        socket.write_all(&preface).unwrap();
        let mut client = Self {
            socket,
            decoder: Decoder::default(),
            streams: BTreeMap::new(),
            next: 1,
            limit: usize::MAX,
        };
        assert_eq!(client.receive(), SETTINGS);
        client
    }

    fn send(&mut self, kind: u8, flags: u8, id: u32, payload: &[u8]) {
        let mut packet = Vec::new();
        frame(&mut packet, kind, flags, id, payload);
        self.socket.write_all(&packet).unwrap();
    }

    fn headers(&mut self, id: u32, fields: &[(&str, &str)], end: bool) {
        let mut block = Vec::new();
        let mut encoder = Encoder::default();
        for (name, value) in fields {
            encoder
                .encode(
                    (name.as_bytes().to_vec(), value.as_bytes().to_vec(), 0),
                    &mut block,
                )
                .unwrap();
        }
        self.send(HEADERS, END_HEADERS | u8::from(end), id, &block);
    }

    pub fn open(
        &mut self,
        method: &str,
        host: &str,
        path: &str,
        extra: &[(&str, &str)],
        end: bool,
    ) -> Option<u32> {
        if self.streams.len() >= self.limit {
            return None;
        }
        let id = self.next;
        self.next += 2;
        let mut fields = vec![
            (":method", method),
            (":scheme", "https"),
            (":authority", host),
            (":path", path),
        ];
        fields.extend_from_slice(extra);
        self.headers(id, &fields, end);
        self.streams.insert(id, Stream::default());
        Some(id)
    }

    pub fn begin(&mut self, host: &str, path: &str, fields: &[(&str, &str)]) -> u32 {
        self.open("GET", host, path, fields, true).unwrap()
    }

    pub fn get(&mut self, host: &str, path: &str, fields: &[(&str, &str)]) -> Response {
        let id = self.begin(host, path, fields);
        self.finish(id).0
    }

    pub fn data(&mut self, id: u32, pieces: &[&[u8]], end: bool) {
        // Preserve each DATA frame in a single TLS write for the batching test.
        let mut packet = Vec::new();
        for (i, piece) in pieces.iter().enumerate() {
            let flags = u8::from(end && i + 1 == pieces.len());
            frame(&mut packet, DATA, flags, id, piece);
        }
        self.socket.write_all(&packet).unwrap();
    }

    pub fn trailers(&mut self, id: u32, fields: &[(&str, &str)]) {
        self.headers(id, fields, true);
    }

    pub fn cancel(&mut self, id: u32) {
        self.streams.remove(&id).unwrap();
        self.send(RST_STREAM, 0, id, &8_u32.to_be_bytes());
    }

    fn receive(&mut self) -> u8 {
        let mut header = [0; 9];
        self.socket
            .read_exact(&mut header)
            .expect("expected an HTTP/2 frame");
        let size = u32::from_be_bytes([0, header[0], header[1], header[2]]) as usize;
        assert!(size <= 16384);
        let (kind, flags) = (header[3], header[4]);
        let id = u32::from_be_bytes(header[5..].try_into().unwrap());
        let mut payload = vec![0; size];
        self.socket.read_exact(&mut payload).unwrap();
        match kind {
            SETTINGS if flags & ACK == 0 => {
                let (settings, remainder) = payload.as_chunks::<6>();
                assert!(remainder.is_empty(), "incomplete HTTP/2 setting");
                for setting in settings {
                    if setting[..2] == [0, 3] {
                        self.limit = u32::from_be_bytes(setting[2..].try_into().unwrap()) as usize;
                    }
                }
                self.send(SETTINGS, ACK, 0, &[]);
            }
            PING if flags & ACK == 0 => self.send(PING, ACK, 0, &payload),
            GOAWAY => assert_eq!(&payload[4..8], &[0; 4]),
            SETTINGS | PING | WINDOW_UPDATE => {}
            HEADERS | DATA | RST_STREAM => {
                let stream = self.streams.get_mut(&id).expect("unknown response stream");
                match kind {
                    HEADERS => {
                        assert_eq!(
                            flags & !END_STREAM,
                            END_HEADERS,
                            "expected a single unpadded header block"
                        );
                        let mut headers = Vec::new();
                        self.decoder.decode(&mut payload, &mut headers).unwrap();
                        let fields: Fields = headers
                            .into_iter()
                            .map(|(name, value, _)| {
                                (
                                    String::from_utf8(name).unwrap(),
                                    String::from_utf8(value).unwrap(),
                                )
                            })
                            .collect();
                        if let Some((_, status)) = fields.iter().find(|(key, _)| key == ":status") {
                            let status: u16 = status.parse().unwrap();
                            if status >= 200 {
                                assert!(stream.status.replace(status).is_none());
                                stream.headers = fields;
                            }
                        } else {
                            assert!(stream.status.is_some());
                            stream.trailers = fields;
                        }
                    }
                    DATA => {
                        assert_eq!(flags & !END_STREAM, 0, "unexpected DATA padding");
                        stream.data.extend(payload);
                    }
                    _ => stream.reset = Some(u32::from_be_bytes(payload.try_into().unwrap())),
                }
                stream.ended = flags & END_STREAM != 0 || kind == RST_STREAM;
            }
            _ => panic!("unexpected HTTP/2 frame type {kind}"),
        }
        kind
    }

    pub fn read_data(&mut self, id: u32) -> Vec<u8> {
        while self.streams[&id].data.is_empty() {
            assert!(!self.streams[&id].ended);
            self.receive();
        }
        std::mem::take(&mut self.streams.get_mut(&id).unwrap().data)
    }

    fn completed(&mut self, id: u32) -> Stream {
        while !self.streams[&id].ended {
            self.receive();
        }
        self.streams.remove(&id).unwrap()
    }

    pub fn expect_reset(&mut self, id: u32) -> u32 {
        let stream = self.completed(id);
        assert!(stream.status.is_none() && stream.data.is_empty());
        stream.reset.expect("expected RST_STREAM")
    }

    pub fn finish(&mut self, id: u32) -> (Response, Fields) {
        let stream = self.completed(id);
        assert_eq!(stream.reset, None);
        (
            Response {
                status: stream.status.expect("missing final status"),
                headers: stream.headers,
                body: stream.data,
            },
            stream.trailers,
        )
    }
}
