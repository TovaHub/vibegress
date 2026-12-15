use super::Transfer;
use crate::upstream::{BoxError, Failure, Group, Lease, Payload, Upload};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt;
use hyper::{
    Request, Response, Version,
    body::{Body, Frame, Incoming, SizeHint},
    header::HeaderName,
};
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    task::{Context, Poll},
};
use tokio::sync::mpsc;
use tokio::time::{Duration, Sleep, sleep};

pub(super) async fn send(
    req: Request<Payload>,
    group: &Group,
    allowed: Vec<HeaderName>,
    count: Arc<AtomicU64>,
    allow_retry: bool,
) -> Result<(Response<Incoming>, Lease), Failure> {
    let (mut parts, body) = req.into_parts();
    let h1 = parts.version == Version::HTTP_11;
    parts.version = Version::HTTP_11;
    let (deadline, upload) = group.deadline(body.is_end_stream());
    let mut batches = None;
    let body = if let Some(upload) = upload {
        let direction = Direction::Upload(upload, count);
        if body.size_hint().exact().is_none() && !parts.headers.contains_key("expect") {
            let (tx, rx) = mpsc::channel(1);
            let mut source = Batches {
                body,
                pending: None,
                h1,
            };
            // Keep a preread group with its headers, even on a warm pool.
            // Never wait for a client that sent only headers.
            if h1 && let Poll::Ready(Some(item)) = source.ready().await {
                let first = source.collect(item).await;
                tx.send(first).await.expect("new queue has a receiver");
            }
            batches = Some(source.run(tx));
            Pipe::new(Queued { rx, end: false }, allowed, direction).boxed_unsync()
        } else {
            Pipe::new(body, allowed, direction).boxed_unsync()
        }
    } else {
        body
    };
    let send = group.send(Request::from_parts(parts, body), allow_retry, deadline);
    let Some(batches) = batches else {
        return send.await;
    };
    // Keep decoding in the client connection task. A final response drops
    // the producer immediately, even while it is waiting for capacity.
    tokio::pin!(send);
    tokio::select! {
        biased;
        () = batches => send.await,
        result = &mut send => result,
    }
}

type Item = Result<Frame<Bytes>, BoxError>;

struct Queued {
    rx: mpsc::Receiver<(Item, bool)>,
    end: bool,
}
impl Body for Queued {
    type Data = Bytes;
    type Error = BoxError;

    fn is_end_stream(&self) -> bool {
        self.end
    }
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        Poll::Ready(std::task::ready!(self.rx.poll_recv(cx)).map(|(item, end)| {
            self.end = end;
            item
        }))
    }
}

struct Batches {
    body: Payload,
    pending: Option<Item>,
    h1: bool,
}

impl Batches {
    async fn ready(&mut self) -> Poll<Option<Item>> {
        std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut self.body).poll_frame(cx))).await
    }

    async fn run(mut self, tx: mpsc::Sender<(Item, bool)>) {
        // Reserve before polling so a slow origin allows only one queued
        // batch and one lookahead frame, including trailers and errors.
        while let Ok(slot) = tx.reserve().await {
            let item = match self.pending.take() {
                Some(item) => item,
                None => match self.body.frame().await {
                    Some(item) => item,
                    None => break,
                },
            };
            let batch = self.collect(item).await;
            let end = batch.1;
            slot.send(batch);
            if end {
                break;
            }
        }
    }

    async fn collect(&mut self, mut item: Item) -> (Item, bool) {
        let mut end = item.is_err() || self.body.is_end_stream();
        if !end && let Some(data) = item.as_mut().ok().and_then(Frame::data_mut) {
            const LIMIT: usize = 8192;
            let mut joined = BytesMut::new();
            for _ in 1..32 {
                let len = joined.len().max(data.len());
                if len >= LIMIT || end {
                    break;
                }
                // Hyper H1 supplies one frame per read turn. Let the
                // driver refill once without waiting for network input.
                if self.h1 {
                    tokio::task::yield_now().await;
                }
                let next = match self.ready().await {
                    Poll::Pending => break,
                    Poll::Ready(None) => {
                        end = true;
                        break;
                    }
                    Poll::Ready(Some(next)) => next,
                };
                let Some(bytes) = next
                    .as_ref()
                    .ok()
                    .and_then(Frame::data_ref)
                    .filter(|bytes| bytes.len() <= LIMIT - len)
                else {
                    self.pending = Some(next);
                    break;
                };
                if joined.is_empty() {
                    joined.reserve(len + bytes.len());
                    joined.extend_from_slice(data);
                }
                joined.extend_from_slice(bytes);
                end = self.body.is_end_stream();
            }
            if !joined.is_empty() {
                *data = joined.freeze();
            }
        }
        (item, end)
    }
}

pub(super) async fn discard(body: &mut Incoming) {
    // Closing with an unread response can reset the origin between its
    // header and body writes. Never wait indefinitely for a discarded page.
    let _ = tokio::time::timeout(std::time::Duration::from_millis(50), async {
        let mut remaining = 64 * 1024;
        while let Some(Ok(frame)) = body.frame().await {
            if let Some(data) = frame.data_ref() {
                if data.len() >= remaining {
                    break;
                }
                remaining -= data.len();
            }
        }
    })
    .await;
}

pub(super) fn download(
    body: Incoming,
    allowed: Vec<HeaderName>,
    transfer: Transfer,
    idle: Duration,
) -> Payload {
    Pipe::new(body, allowed, Direction::Download(transfer, idle)).boxed_unsync()
}

enum Direction {
    Upload(Upload, Arc<AtomicU64>),
    Download(Transfer, Duration),
}
struct Pipe<B> {
    source: B,
    trailers: Vec<HeaderName>,
    timeout: Option<Pin<Box<Sleep>>>,
    pending_error: Option<BoxError>,
    direction: Option<Direction>,
}
impl<B: Body> Pipe<B> {
    fn new(source: B, trailers: Vec<HeaderName>, direction: Direction) -> Self {
        let mut pipe = Self {
            source,
            trailers,
            timeout: None,
            pending_error: None,
            direction: Some(direction),
        };
        if pipe.source.is_end_stream() {
            pipe.finish(true);
        }
        pipe
    }

    fn finish(&mut self, ok: bool) {
        match self.direction.take() {
            Some(Direction::Download(mut work, _)) => {
                work.lease.finish(ok);
                work.log.reason = if ok { "complete" } else { "truncated" };
            }
            Some(Direction::Upload(upload, _)) if ok => upload.complete(),
            _ => {}
        }
    }
}
impl<B> Body for Pipe<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;
    fn is_end_stream(&self) -> bool {
        self.direction.is_none() && self.pending_error.is_none()
    }
    fn size_hint(&self) -> SizeHint {
        self.source.size_hint()
    }
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        if let Some(error) = self.pending_error.take() {
            return Poll::Ready(Some(Err(error)));
        }
        if self.is_end_stream() {
            return Poll::Ready(None);
        }
        if let Some(Direction::Upload(upload, _)) = &mut self.direction {
            std::task::ready!(upload.poll_open(cx))?;
        }
        let next = Pin::new(&mut self.source).poll_frame(cx);
        let result = match next {
            Poll::Pending => {
                let idle = match self.direction.as_ref().unwrap() {
                    Direction::Upload(upload, _) => {
                        upload.waiting();
                        return Poll::Pending;
                    }
                    Direction::Download(_, idle) => *idle,
                };
                let timer = self.timeout.get_or_insert_with(|| Box::pin(sleep(idle)));
                if timer.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                self.finish(false);
                Some(Err(
                    std::io::Error::from(std::io::ErrorKind::TimedOut).into()
                ))
            }
            Poll::Ready(None) => {
                self.finish(true);
                None
            }
            Poll::Ready(Some(Err(e))) => {
                let download = matches!(self.direction, Some(Direction::Download(..)));
                self.finish(false);
                if download {
                    // Hyper can poll the body before flushing the final head.
                    // Give the writer a flush opportunity, then propagate the
                    // original error without ever signaling a clean EOF.
                    self.pending_error = Some(e.into());
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                Some(Err(e.into()))
            }
            Poll::Ready(Some(Ok(mut frame))) => {
                if let Some(data) = frame.data_ref().filter(|data| !data.is_empty()) {
                    match self.direction.as_mut().unwrap() {
                        Direction::Download(work, _) => {
                            work.log.bytes += data.len() as u64;
                            self.timeout = None;
                        }
                        Direction::Upload(upload, count) => {
                            count.fetch_add(data.len() as u64, Relaxed);
                            upload.progress();
                        }
                    }
                }
                if let Some(fields) = frame.trailers_mut() {
                    let mut kept = hyper::HeaderMap::new();
                    for (k, v) in fields.iter() {
                        if self.trailers.contains(k) {
                            kept.append(k, v.clone());
                        }
                    }
                    if kept.is_empty() {
                        self.finish(true);
                        return Poll::Ready(None);
                    }
                    *fields = kept;
                }
                if self.source.is_end_stream() || frame.is_trailers() {
                    self.finish(true);
                }
                Some(Ok(frame))
            }
        };
        Poll::Ready(result)
    }
}
