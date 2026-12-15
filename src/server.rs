mod http;
mod http3;
use crate::{
    config::{self, Settings},
    control::{Message, Work, Writer},
    live::{Publisher, Reader},
    management::{self, Request, error},
    proxy::Sessions,
    routing,
    store::Store,
    telemetry::Metrics,
};
use anyhow::{Context, Result, ensure};
use http_body_util::BodyExt;
use hyper::{
    server::conn::{http1, http2},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
    time::{interval, timeout},
};
use tokio_rustls::LazyConfigAcceptor;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

struct State {
    settings: Arc<Settings>,
    live: Reader,
    metrics: Arc<Metrics>,
    sessions: Sessions,
    requests: Arc<Semaphore>,
    handshakes: Arc<Semaphore>,
    drain: CancellationToken,
}
fn limits(s: &Settings) -> serde_json::Value {
    serde_json::json!({
        "connections": s.connections, "requests": config::REQUESTS,
        "handshakes": config::HANDSHAKES, "h2_streams": config::H2_STREAMS,
        "upgrades": config::UPGRADES, "attempts": config::ATTEMPTS,
        "per_origin": config::PER_ORIGIN, "idle_sockets": config::IDLE_POOLS,
        "header_bytes": config::HEADERS, "h2_send_buffer": 32768,
        "admin": config::ADMIN,"plans": config::PLANS,
        "frame_bytes": management::MAX,"drain_seconds": s.drain_seconds
    })
}

async fn drive<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    io: T,
    ctx: http::Connection,
    h2: bool,
) -> Result<()> {
    let ctx = Arc::new(ctx);
    let drain = ctx.state.drain.clone();
    let handler = ctx.clone();
    let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
        handler
            .clone()
            .handle(req.map(|b| b.map_err(Into::into).boxed_unsync()))
    });
    if h2 {
        let mut builder = http2::Builder::new(TokioExecutor::new());
        builder
            .max_concurrent_streams(config::H2_STREAMS)
            .initial_stream_window_size(32768)
            .initial_connection_window_size(131072)
            .max_send_buf_size(32768)
            .max_header_list_size(config::HEADERS as u32)
            .timer(TokioTimer::new())
            .keep_alive_interval(Duration::from_secs(45))
            .keep_alive_timeout(Duration::from_secs(15));
        let conn = builder.serve_connection(TokioIo::new(io), service);
        tokio::pin!(conn);
        tokio::select! {
            result=&mut conn=>result?,
            _=drain.cancelled()=>{conn.as_mut().graceful_shutdown();conn.await?;}
        }
    } else {
        let mut builder = http1::Builder::new();
        builder
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(15))
            .max_buf_size(config::HEADERS);
        // Count successful plaintext writes from the accepted 101 through
        // tunnel close, including any bytes queued with the handshake.
        let counted = tokio_util::io::InspectWriter::new(io, move |bytes| {
            if let Some(total) = ctx.upgrade_sent.get() {
                total.fetch_add(bytes.len() as u64, Relaxed);
            }
        });
        let conn = builder
            .serve_connection(TokioIo::new(counted), service)
            .with_upgrades();
        tokio::pin!(conn);
        tokio::select! {
            result=&mut conn=>result?,
            _=drain.cancelled()=>{conn.as_mut().graceful_shutdown();conn.await?;}
        }
    }
    Ok(())
}

impl http::Connection {
    fn certificate(&self, sni: &str) -> Result<Arc<rustls::ServerConfig>> {
        let name = routing::host(sni)?;
        let view = self.state.live.read();
        let site = routing::site(&view.sites, &name).context("unknown SNI")?;
        let cert = site
            .certificate
            .as_ref()
            .filter(|c| c.valid())
            .context("pending")?;
        let bound = self
            .identity
            .get_or_init(|| (name.clone(), site.identity.clone()));
        ensure!(bound.0 == name && bound.1 == site.identity, "site changed");
        Ok(cert.config.clone())
    }
}

async fn connection(socket: TcpStream, state: Arc<State>, secure: bool) -> Result<()> {
    socket.set_nodelay(true)?;
    let ctx = http::Connection::new(state.clone(), socket.peer_addr()?, secure);
    if !secure {
        return drive(socket, ctx, false).await;
    }
    let slot = state.handshakes.clone().try_acquire_owned()?;
    let tls = timeout(Duration::from_secs(8), async {
        let start = LazyConfigAcceptor::new(Default::default(), socket).await?;
        let config =
            ctx.certificate(start.client_hello().server_name().context("SNI required")?)?;
        Ok::<_, anyhow::Error>(start.into_stream(config).await?)
    })
    .await??;
    drop(slot);
    let h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2");
    drive(tls, ctx, h2).await
}

async fn admin(mut socket: UnixStream, uid: u32, queue: mpsc::Sender<Work>) -> Result<()> {
    let peer = socket.peer_cred()?.uid();
    let response = if peer != uid && peer != 0 {
        error("forbidden", "operator UID required")
    } else {
        match management::receive::<Request>(&mut socket).await {
            Ok(request)
                if request.version == 1
                    && !request.request_id.is_empty()
                    && request.request_id.len() <= 128 =>
            {
                let (reply, receive) = oneshot::channel();
                let job = Message {
                    uid: peer,
                    request,
                    reply,
                };
                if queue.try_send(Work::Request(Box::new(job))).is_err() {
                    error("busy", "writer unavailable")
                } else {
                    receive.await?
                }
            }
            Ok(_) => error("bad_protocol", "version 1 and a request ID required"),
            Err(_) => error("invalid_input", "invalid management frame"),
        }
    };
    management::send(&mut socket, &response).await
}

pub async fn run(path: PathBuf, settings: Settings) -> Result<()> {
    // Include both halves of tunnels and headroom for control, DNS, CA and state.
    let minimum = usize::from(settings.connections)
        + config::ATTEMPTS
        + config::IDLE_POOLS
        + config::UPGRADES
        + config::ADMIN
        + 96;
    ensure!(
        rustix::process::getrlimit(rustix::process::Resource::Nofile)
            .current
            .is_none_or(|limit| limit >= minimum as u64),
        "raise the open file limit to at least {minimum}"
    );
    let store = Store::open(path.clone())?;
    let uid = path.metadata()?.uid();
    ensure!(
        uid == rustix::process::geteuid().as_raw(),
        "state must belong to the service user"
    );
    let http = TcpListener::bind(settings.http).await?;
    let https = match settings.https {
        Some(addr) => Some(TcpListener::bind(addr).await?),
        None => None,
    };
    let quic = settings
        .https
        .filter(|_| settings.http3)
        .map(http3::Listener::bind)
        .transpose()?
        .map(Arc::new);
    let socket = path.join("admin.sock");
    if let Ok(meta) = socket.symlink_metadata() {
        ensure!(meta.file_type().is_socket(), "admin path is not a socket");
        match UnixStream::connect(&socket).await {
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                std::fs::remove_file(&socket)?
            }
            _ => anyhow::bail!("admin socket in use"),
        }
    }
    let local = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    let settings = Arc::new(settings);
    let state = Arc::new(State {
        settings: settings.clone(),
        live: Reader::default(),
        metrics: Metrics::start(),
        sessions: Sessions {
            upgrades: Arc::new(Semaphore::new(config::UPGRADES)),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        },
        requests: Arc::new(Semaphore::new(config::REQUESTS)),
        handshakes: Arc::new(Semaphore::new(config::HANDSHAKES)),
        drain: CancellationToken::new(),
    });
    let writer = Writer::new(
        store,
        settings.clone(),
        state.metrics.clone(),
        Publisher(state.live.clone()),
        limits(&settings),
    )?;
    let (queue, rx) = mpsc::channel(32);
    let mut owner = tokio::task::spawn_blocking(move || writer.run(rx));
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut tick = interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut tasks = JoinSet::new();
    let connections = Arc::new(Semaphore::new(settings.connections.into()));
    let admins = Arc::new(Semaphore::new(config::ADMIN));
    enum Accepted {
        Tcp(TcpStream, bool),
        Quic(Box<quinn::Incoming>, Arc<http3::Listener>),
    }
    loop {
        let accepted = tokio::select! {
            _=term.recv()=>break,
            _=interrupt.recv()=>break,
            _=&mut owner=>anyhow::bail!("control stopped"),
            _=tick.tick()=>{let _=queue.try_send(Work::Tick);continue}
            Some(result) = tasks.join_next() => {
                if result.is_err() { eprintln!("connection task failed"); }
                continue
            },
            incoming=local.accept()=>{
                let (stream,_)=incoming?;
                if let Ok(permit) = admins.clone().try_acquire_owned() {
                    let send = queue.clone();
                    tasks.spawn(async move {
                        let _slot = permit;
                        let _ = timeout(Duration::from_secs(10), admin(stream, uid, send)).await;
                    });
                } else {
                    state.metrics.saturated.fetch_add(1, Relaxed);
                }
                continue
            }
            accepted=http.accept()=>Accepted::Tcp(accepted?.0,false),
            accepted=async{https.as_ref().unwrap().accept().await},if https.is_some()=>Accepted::Tcp(accepted?.0,true),
            incoming=async {
                let listener = quic.as_ref().unwrap();
                (listener.accept().await, listener.clone())
            },if quic.is_some()=>Accepted::Quic(Box::new(incoming.0.context("HTTP/3 listener stopped")?),incoming.1),
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            state.metrics.saturated.fetch_add(1, Relaxed);
            continue;
        };
        let shared = state.clone();
        tasks.spawn(async move {
            let _slot = permit;
            match accepted {
                Accepted::Tcp(socket, secure) => {
                    let _ = connection(socket, shared, secure).await;
                }
                Accepted::Quic(incoming, listener) => {
                    let _ = listener.serve(*incoming, shared).await;
                }
            }
        });
    }
    drop((local, http, https));
    if let Some(listener) = quic {
        listener.stop();
    }
    let _ = std::fs::remove_file(&socket);
    state.drain.cancel();
    let _ = queue.send(Work::Stop).await;
    let drain = async {
        while tasks.join_next().await.is_some() {}
        state.sessions.tasks.close();
        state.sessions.tasks.wait().await;
    };
    let mut forced = 0;
    if timeout(Duration::from_secs(settings.drain_seconds.into()), drain)
        .await
        .is_err()
    {
        forced = tasks.len() + state.sessions.tasks.len();
        state.sessions.stop.cancel();
        tasks.shutdown().await;
        state.sessions.tasks.close();
        state.sessions.tasks.wait().await;
    }
    let _store = owner.await?;
    state.metrics.flush(forced).await;
    Ok(())
}
