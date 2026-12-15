use super::{Metrics, Payload};
use hyper::{
    HeaderMap, Request, Response, Uri,
    body::Incoming,
    header::{CONTENT_LENGTH, TRANSFER_ENCODING},
};
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};
use hyper_util::{
    client::legacy::{
        Client,
        connect::{Connected, Connection, capture_connection},
    },
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use std::{
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, atomic::Ordering},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};
use tower_service::Service;

// Reserve reuse capacity for the lifetime of a socket, including TLS and
// in-flight work. A connection without a slot still serves its first request.
struct Socket {
    tcp: TcpStream,
    reuse: Option<OwnedSemaphorePermit>,
}

impl Connection for Socket {
    fn connected(&self) -> Connected {
        let info = self.tcp.connected();
        if self.reuse.is_none() {
            info.poison();
        }
        info
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

#[derive(Clone)]
struct Endpoint {
    addr: SocketAddr,
    metrics: Arc<Metrics>,
    idle: Arc<Semaphore>,
}

impl Service<Uri> for Endpoint {
    type Response = TokioIo<Socket>;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, _: Uri) -> Self::Future {
        let addr = self.addr;
        let idle = self.idle.clone();
        self.metrics.dials.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let tcp = TcpStream::connect(addr).await?;
            tcp.set_nodelay(true)?;
            Ok(TokioIo::new(Socket {
                tcp,
                reuse: idle.try_acquire_owned().ok(),
            }))
        })
    }
}

#[derive(Clone)]
struct Connect(HttpsConnector<Endpoint>, Duration);
impl Service<Uri> for Connect {
    type Response = MaybeHttpsStream<TokioIo<Socket>>;
    type Error = super::BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }
    fn call(&mut self, uri: Uri) -> Self::Future {
        let dial = timeout(self.1, self.0.call(uri));
        Box::pin(async move { dial.await? })
    }
}

#[derive(Clone)]
pub struct Pool {
    client: Client<Connect, Payload>,
}

// Hyper handles the wire format. Require a single length or a single
// chunked coding before accepting an origin response, including error pages.
fn valid_framing(fields: &HeaderMap) -> bool {
    let mut lengths = fields.get_all(CONTENT_LENGTH).iter();
    let mut codings = fields.get_all(TRANSFER_ENCODING).iter();
    match (lengths.next(), codings.next()) {
        (None, None) => true,
        (Some(length), None) => lengths.next().is_none() && !length.as_bytes().contains(&b','),
        (None, Some(coding)) => {
            codings.next().is_none() && coding.as_bytes().eq_ignore_ascii_case(b"chunked")
        }
        (Some(_), Some(_)) => false,
    }
}

impl Pool {
    pub fn new(addr: SocketAddr, transport: &super::Transport, connect: Duration) -> Self {
        let endpoint = Endpoint {
            addr,
            metrics: transport.metrics.clone(),
            idle: transport.idle.clone(),
        };
        let connector = Connect(
            HttpsConnector::from((endpoint, transport.tls.clone())),
            connect,
        );
        Self {
            client: Client::builder(TokioExecutor::new())
                .pool_timer(TokioTimer::new())
                .pool_idle_timeout(Duration::from_secs(20))
                .pool_max_idle_per_host(crate::config::PER_ORIGIN)
                .retry_canceled_requests(false)
                .http1_max_buf_size(crate::config::HEADERS)
                .build(connector),
        }
    }
    pub async fn send(
        &self,
        mut req: Request<Payload>,
    ) -> Result<Response<Incoming>, super::Failure> {
        let connection = capture_connection(&mut req);
        let response = self.client.request(req).await.map_err(|e| {
            let mut source = std::error::Error::source(&e);
            while let Some(err) = source {
                if err
                    .downcast_ref::<hyper::Error>()
                    .is_some_and(hyper::Error::is_user)
                {
                    return super::Failure::Upload;
                }
                if err.is::<tokio::time::error::Elapsed>() {
                    return super::Failure::Timeout;
                }
                source = err.source();
            }
            if e.is_connect() {
                super::Failure::Connect
            } else {
                super::Failure::Protocol
            }
        })?;
        if !valid_framing(response.headers()) {
            if let Some(info) = connection.connection_metadata().as_ref() {
                info.poison();
            }
            return Err(super::Failure::Protocol);
        }
        Ok(response)
    }
}
