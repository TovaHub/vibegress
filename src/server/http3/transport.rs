//! Bridge h3's polling interface to Quinn. A request must be able to observe
//! STOP_SENDING even while no response bytes are available to write.
use bytes::{Buf, Bytes};
use h3::quic::{
    self, ConnectionErrorIncoming as Closed, StreamErrorIncoming as Error, StreamId, WriteBuf,
};
use quinn::{Connection, ConnectionError, ReadError, RecvStream, SendStream, VarInt, WriteError};
use std::{
    collections::HashMap,
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
};

type Pending<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Operation<T> = Option<Pending<Result<T, ConnectionError>>>;
type Pair = (SendStream, RecvStream);

// split() and take() run back to back without an await. Concurrent request
// tasks on the same connection can split in any order.
#[derive(Default, Clone)]
pub(super) struct Stops(Arc<Mutex<HashMap<StreamId, Pending<bool>>>>);

impl Stops {
    pub(super) fn take(&self, id: StreamId) -> Option<Pending<bool>> {
        self.0.lock().unwrap().remove(&id)
    }
}

pub(super) struct Transport {
    connection: Connection,
    stops: Stops,
    requests: Operation<Pair>,
    controls: Operation<RecvStream>,
    outgoing: Operation<SendStream>,
    bidi: Operation<Pair>,
}

impl Transport {
    pub(super) fn new(connection: Connection, stops: Stops) -> Self {
        Self {
            connection,
            stops,
            requests: None,
            controls: None,
            outgoing: None,
            bidi: None,
        }
    }
}

// Quinn's accept and open futures retain the wakeup registration across polls.
fn drive<T>(
    cx: &mut Context<'_>,
    slot: &mut Operation<T>,
    start: impl FnOnce() -> Pending<Result<T, ConnectionError>>,
) -> Poll<Result<T, Closed>> {
    let result = ready!(slot.get_or_insert_with(start).as_mut().poll(cx));
    *slot = None;
    Poll::Ready(result.map_err(closed))
}

fn closed(err: ConnectionError) -> Closed {
    match err {
        ConnectionError::TimedOut => Closed::Timeout,
        ConnectionError::ApplicationClosed(e) => Closed::ApplicationClose {
            error_code: e.error_code.into(),
        },
        ConnectionError::ConnectionClosed(e) => Closed::ConnectionClosed {
            error_code: e.error_code.into(),
        },
        other => Closed::Undefined(Arc::new(other)),
    }
}

fn lost(connection_error: Closed) -> Error {
    Error::ConnectionErrorIncoming { connection_error }
}

impl quic::Connection<Bytes> for Transport {
    type RecvStream = Receive;
    type OpenStreams = Self;

    fn poll_accept_recv(&mut self, cx: &mut Context<'_>) -> Poll<Result<Receive, Closed>> {
        drive(cx, &mut self.controls, || {
            let conn = self.connection.clone();
            Box::pin(async move { conn.accept_uni().await })
        })
        .map_ok(|r| Stream((), r))
    }

    fn poll_accept_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Duplex, Closed>> {
        drive(cx, &mut self.requests, || {
            let conn = self.connection.clone();
            Box::pin(async move { conn.accept_bi().await })
        })
        .map_ok(|(s, r)| Stream(Output::new(s, self.stops.clone()), r))
    }

    fn opener(&self) -> Self {
        Self::new(self.connection.clone(), self.stops.clone())
    }
}

impl quic::OpenStreams<Bytes> for Transport {
    type BidiStream = Duplex;
    type SendStream = SendOnly;

    fn poll_open_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Duplex, Error>> {
        drive(cx, &mut self.bidi, || {
            let conn = self.connection.clone();
            Box::pin(async move { conn.open_bi().await })
        })
        .map_err(lost)
        .map_ok(|(s, r)| Stream(Output::new(s, self.stops.clone()), r))
    }

    fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<SendOnly, Error>> {
        drive(cx, &mut self.outgoing, || {
            let conn = self.connection.clone();
            Box::pin(async move { conn.open_uni().await })
        })
        .map_err(lost)
        .map_ok(|s| Stream(Output::new(s, self.stops.clone()), ()))
    }

    fn close(&mut self, code: h3::error::Code, reason: &[u8]) {
        self.connection.close(value(code.value()), reason)
    }
}

fn value(n: u64) -> VarInt {
    VarInt::from_u64(n).expect("HTTP/3 error code must be a QUIC varint")
}

fn id(stream: quinn::StreamId) -> StreamId {
    u64::from(stream).try_into().expect("valid QUIC stream ID")
}

pub(super) struct Stream<W, R>(W, R);
pub(super) type Receive = Stream<(), RecvStream>;
pub(super) type SendOnly = Stream<Output, ()>;
type Duplex = Stream<Output, RecvStream>;

pub(super) struct Output {
    stream: SendStream,
    pending: Option<WriteBuf<Bytes>>,
    stops: Stops,
}

impl Output {
    fn new(stream: SendStream, stops: Stops) -> Self {
        Self {
            stream,
            pending: None,
            stops,
        }
    }
}

impl quic::BidiStream<Bytes> for Duplex {
    type SendStream = SendOnly;
    type RecvStream = Receive;

    fn split(self) -> (SendOnly, Receive) {
        let stopped = self.0.stream.stopped();
        self.0.stops.0.lock().unwrap().insert(
            id(self.0.stream.id()),
            Box::pin(async move { matches!(stopped.await, Ok(Some(_))) }),
        );
        (Stream(self.0, ()), Stream((), self.1))
    }
}

impl<W> quic::RecvStream for Stream<W, RecvStream> {
    type Buf = Bytes;

    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, Error>> {
        // read_chunk is cancel safe. Quinn retains the reader waker.
        let read = pin!(self.1.read_chunk(16384, true));
        read.poll(cx)
            .map_ok(|chunk| chunk.map(|c| c.bytes))
            .map_err(|e| match e {
                ReadError::Reset(code) => Error::StreamTerminated {
                    error_code: code.into(),
                },
                ReadError::ConnectionLost(err) => lost(closed(err)),
                other => Error::Unknown(Box::new(other)),
            })
    }

    fn stop_sending(&mut self, code: u64) {
        let _ = self.1.stop(value(code));
    }

    fn recv_id(&self) -> StreamId {
        id(self.1.id())
    }
}

impl<R> quic::SendStream<Bytes> for Stream<Output, R> {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let Some(buf) = &mut self.0.pending else {
            return Poll::Ready(Ok(()));
        };
        while buf.has_remaining() {
            let n =
                ready!(Pin::new(&mut self.0.stream).poll_write(cx, buf.chunk())).map_err(|e| {
                    match e {
                        WriteError::Stopped(code) => Error::StreamTerminated {
                            error_code: code.into(),
                        },
                        WriteError::ConnectionLost(err) => lost(closed(err)),
                        other => Error::Unknown(Box::new(other)),
                    }
                })?;
            buf.advance(n);
        }
        self.0.pending = None;
        Poll::Ready(Ok(()))
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), Error> {
        if self.0.pending.is_some() {
            return Err(lost(Closed::InternalError("previous frame pending".into())));
        }
        self.0.pending = Some(data.into());
        Ok(())
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        ready!(self.poll_ready(cx))?;
        self.0
            .stream
            .finish()
            .map_err(|e| Error::Unknown(Box::new(e)))?;
        Poll::Ready(Ok(()))
    }

    fn reset(&mut self, code: u64) {
        let _ = self.0.stream.reset(value(code));
    }

    fn send_id(&self) -> StreamId {
        id(self.0.stream.id())
    }
}
