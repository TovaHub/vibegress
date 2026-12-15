mod transport;

use super::{State, http::Connection};
use crate::{config, upstream::BoxError};
use anyhow::Result;
use bytes::{Buf, Bytes};
use h3::{
    error::Code,
    server::{RequestResolver, RequestStream},
};
use http_body_util::BodyExt;
use hyper::{
    HeaderMap,
    body::{Body, Frame},
    header::CONTENT_LENGTH,
};
use quinn::{Endpoint, Incoming, ServerConfig, TransportConfig, crypto::rustls::QuicServerConfig};
use rustls::server::{ClientHello, ResolvesServerCert, ResolvesServerCertUsingSni};
use std::{
    fmt, io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::{task::JoinSet, time::timeout};
use tokio_util::sync::CancellationToken;
use transport::{Stops, Transport};

pub(super) struct Listener {
    endpoint: Endpoint,
    config: ServerConfig,
    tls: rustls::ServerConfig,
}

// Each handshake binds its connection to the site selected by that ClientHello.
// Looking the name up again after the handshake would race site replacement.
struct Resolver(Arc<Connection>);
impl fmt::Debug for Resolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resolver")
    }
}
impl ResolvesServerCert for Resolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let config = self.0.certificate(hello.server_name()?).ok()?;
        config.cert_resolver.resolve(hello)
    }
}

impl Listener {
    pub(super) fn bind(addr: SocketAddr) -> Result<Self> {
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(ResolvesServerCertUsingSni::new()));
        tls.alpn_protocols = vec![b"h3".to_vec()];
        tls.send_tls13_tickets = 0;
        tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        let mut transport = TransportConfig::default();
        transport
            .max_concurrent_bidi_streams(config::H2_STREAMS.into())
            .max_concurrent_uni_streams(3u32.into())
            .stream_receive_window(32768u32.into())
            .receive_window(131072u32.into())
            .send_window(32768)
            .datagram_receive_buffer_size(None)
            .datagram_send_buffer_size(0)
            .max_idle_timeout(Some(Duration::from_secs(60).try_into()?));
        let mut config =
            ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls.clone())?));
        config
            .transport_config(Arc::new(transport))
            .migration(false)
            .max_incoming(config::HANDSHAKES);
        let endpoint = Endpoint::server(config.clone(), addr)?;
        Ok(Self {
            endpoint,
            config,
            tls,
        })
    }

    pub(super) async fn accept(&self) -> Option<Incoming> {
        self.endpoint.accept().await
    }

    pub(super) fn stop(&self) {
        self.endpoint.set_server_config(None);
    }

    pub(super) async fn serve(&self, incoming: Incoming, state: Arc<State>) -> Result<()> {
        let slot = state.handshakes.clone().try_acquire_owned()?;
        let ctx = Arc::new(Connection::new(
            state.clone(),
            incoming.remote_address(),
            true,
        ));
        let mut tls = self.tls.clone();
        tls.cert_resolver = Arc::new(Resolver(ctx.clone()));
        let mut config = self.config.clone();
        config.crypto = Arc::new(QuicServerConfig::try_from(tls)?);
        let connecting = incoming.accept_with(Arc::new(config))?;
        let conn = timeout(Duration::from_secs(8), connecting).await??;
        drop(slot);

        let stops = Stops::default();
        let mut h3 = h3::server::builder()
            // Some peers cannot ignore reserved frames after response trailers.
            .send_grease(false)
            .max_field_section_size(config::HEADERS as u64)
            .build(Transport::new(conn, stops.clone()))
            .await?;
        let mut streams = JoinSet::new();
        loop {
            tokio::select! {
                _ = state.drain.cancelled() => {
                    h3.shutdown(0).await?;
                    while let Some(result) = streams.join_next().await {
                        result?;
                    }
                    break;
                }
                Some(result) = streams.join_next() => result?,
                request = h3.accept() => {
                    let Some(resolver) = request? else { break };
                    let context = ctx.clone();
                    let stops = stops.clone();
                    streams.spawn(async move {
                        let _ = exchange(context, resolver, stops).await;
                    });
                }
            }
        }
        Ok(())
    }
}

fn valid_fields(headers: &HeaderMap) -> bool {
    ![
        "connection",
        "keep-alive",
        "proxy-connection",
        "transfer-encoding",
        "upgrade",
    ]
    .iter()
    .any(|k| headers.contains_key(*k))
        && headers
            .get_all("te")
            .iter()
            .all(|v| v.as_bytes().eq_ignore_ascii_case(b"trailers"))
}

async fn exchange(
    ctx: Arc<Connection>,
    resolver: RequestResolver<Transport, Bytes>,
    stops: Stops,
) -> Result<()> {
    let (mut request, stream) =
        timeout(Duration::from_secs(15), resolver.resolve_request()).await??;
    let (mut send, recv) = stream.split();
    let mut stopped = stops
        .take(send.send_id())
        .expect("split registered the send stream");
    let headers = request.headers_mut();
    let length = headers.get(CONTENT_LENGTH).map(|v| {
        v.to_str()
            .ok()
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
    });
    if !valid_fields(headers)
        || headers.get_all(CONTENT_LENGTH).iter().nth(1).is_some()
        || length == Some(None)
    {
        send.stop_stream(Code::H3_MESSAGE_ERROR);
        return Ok(());
    }
    // Keep checking the declared length through FIN. H1 uses its own framing
    // so its encoder cannot finish early and miss an inconsistent suffix.
    headers.remove(CONTENT_LENGTH);
    let mut body = Upload {
        recv,
        remaining: length.flatten(),
        trailers: false,
        end: false,
        first: None,
    };
    if let Poll::Ready(Some(frame)) =
        std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut body).poll_frame(cx))).await
    {
        body.first = Some(frame);
    }
    let cancelled = CancellationToken::new();
    request.extensions_mut().insert(cancelled.clone());
    tokio::select! {
        biased;
        _ = async {
            if (&mut stopped).await {
                cancelled.cancel();
            }
        } => Ok(()),
        result = respond(ctx, request.map(|_| body.boxed_unsync()), send) => {
            result?;
            // finish() only queues FIN. Closing h3 before acknowledgement
            // can discard the last bytes during graceful shutdown.
            stopped.await;
            Ok(())
        }
    }
}

async fn respond(
    ctx: Arc<Connection>,
    request: hyper::Request<crate::upstream::Payload>,
    mut send: RequestStream<transport::SendOnly, Bytes>,
) -> Result<()> {
    let Ok(response) = ctx.handle(request).await else {
        send.stop_stream(Code::H3_REQUEST_CANCELLED);
        return Ok(());
    };
    let (parts, mut payload) = response.into_parts();
    send.send_response(hyper::Response::from_parts(parts, ()))
        .await?;
    while let Some(frame) = payload.frame().await {
        let Ok(frame) = frame else {
            send.stop_stream(Code::H3_INTERNAL_ERROR);
            return Ok(());
        };
        match frame.into_data() {
            Ok(bytes) => send.send_data(bytes).await?,
            Err(frame) => {
                if let Ok(fields) = frame.into_trailers() {
                    send.send_trailers(fields).await?;
                }
            }
        }
    }
    send.finish().await?;
    Ok(())
}

type Item = Result<Frame<Bytes>, BoxError>;

struct Upload {
    recv: RequestStream<transport::Receive, Bytes>,
    remaining: Option<u64>,
    trailers: bool,
    end: bool,
    first: Option<Item>,
}

impl Body for Upload {
    type Data = Bytes;
    type Error = BoxError;

    fn is_end_stream(&self) -> bool {
        self.end && self.first.is_none()
    }

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        if let Some(frame) = self.first.take() {
            return Poll::Ready(Some(frame));
        }
        if self.end {
            return Poll::Ready(None);
        }
        if !self.trailers {
            if let Some(mut data) = ready!(self.recv.poll_recv_data(cx))? {
                let n = data.remaining();
                if let Some(left) = &mut self.remaining {
                    *left = left
                        .checked_sub(n as u64)
                        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
                }
                return Poll::Ready(Some(Ok(Frame::data(data.copy_to_bytes(n)))));
            }
            if self.remaining.is_some_and(|n| n != 0) {
                return Poll::Ready(Some(
                    Err(io::Error::from(io::ErrorKind::InvalidData).into()),
                ));
            }
            self.trailers = true;
        }
        let trailers = ready!(self.recv.poll_recv_trailers(cx))?;
        self.end = true;
        Poll::Ready(trailers.map(|t| Ok(Frame::trailers(t))))
    }
}
