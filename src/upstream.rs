mod pool;
use crate::{
    config::{self, Retry, Route, Settings},
    telemetry::Metrics,
};
use bytes::Bytes;
use hickory_resolver::{
    TokioResolver,
    config::{NameServerConfig, ResolverConfig},
    net::runtime::TokioRuntimeProvider,
};
use http_body_util::{BodyExt, Empty, combinators::UnsyncBoxBody};
use hyper::{Request, Response, StatusCode, Uri, body::Incoming};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch},
    time::{Instant as Timer, sleep_until, timeout_at},
};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Payload = UnsyncBoxBody<Bytes, BoxError>;
pub fn empty() -> Payload {
    Empty::new().map_err(|x| match x {}).boxed_unsync()
}

pub struct Transport {
    settings: Arc<Settings>,
    metrics: Arc<Metrics>,
    dns: TokioResolver,
    tls: Arc<rustls::ClientConfig>,
    slots: Arc<Semaphore>,
    idle: Arc<Semaphore>,
}
impl Transport {
    pub fn new(
        settings: Arc<Settings>,
        roots: rustls::RootCertStore,
        metrics: Arc<Metrics>,
    ) -> anyhow::Result<Arc<Self>> {
        let mut builder = match settings.dns {
            Some(address) => {
                let mut ns = NameServerConfig::udp_and_tcp(address.ip());
                for link in &mut ns.connections {
                    link.port = address.port()
                }
                TokioResolver::builder_with_config(
                    ResolverConfig::from_parts(None, vec![], vec![ns]),
                    TokioRuntimeProvider::default(),
                )
            }
            None => TokioResolver::builder_tokio()?,
        };
        builder.options_mut().positive_max_ttl = Some(Duration::from_secs(60));
        builder.options_mut().negative_max_ttl = Some(Duration::from_secs(5));
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        Ok(Arc::new(Self {
            settings,
            metrics,
            dns: builder.build()?,
            tls: Arc::new(tls),
            slots: Arc::new(Semaphore::new(config::ATTEMPTS)),
            idle: Arc::new(Semaphore::new(config::IDLE_POOLS)),
        }))
    }
}

struct Addresses {
    expires: Instant,
    stale: Instant,
    eligible: Vec<SocketAddr>,
    pools: BTreeMap<SocketAddr, pool::Pool>,
    next: usize,
    denied: bool,
}
struct Origin {
    uri: Uri,
    transport: Arc<Transport>,
    connect: Duration,
    slots: Arc<Semaphore>,
    addresses: Mutex<Addresses>,
    refresh: Arc<Semaphore>,
    health: Arc<Mutex<Health>>,
}
#[derive(Default)]
struct Health {
    failures: u32,
    until: Option<Instant>,
    probing: bool,
}
pub struct Lease {
    _local: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
    _upload: Option<oneshot::Sender<()>>,
    health: Arc<Mutex<Health>>,
    max_fails: u32,
    probe: bool,
}
impl Lease {
    pub fn finish(&mut self, ok: bool) {
        let mut h = self.health.lock().unwrap();
        if ok {
            *h = Health::default();
        } else {
            h.failures = h.failures.saturating_add(1);
            if self.max_fails != 0 && h.failures >= self.max_fails {
                h.until = Some(Instant::now() + Duration::from_secs(5));
            }
        }
        if self.probe {
            h.probing = false;
            self.probe = false;
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if self.probe {
            self.health.lock().unwrap().probing = false;
        }
    }
}
impl Origin {
    fn lease(&self) -> Option<Lease> {
        let mut h = self.health.lock().unwrap();
        if h.probing || h.until.is_some_and(|t| t > Instant::now()) {
            return None;
        }
        let lease = Lease {
            _local: self.slots.clone().try_acquire_owned().ok()?,
            _global: self.transport.slots.clone().try_acquire_owned().ok()?,
            _upload: None,
            health: self.health.clone(),
            max_fails: self.transport.settings.max_fails,
            probe: h.until.is_some(),
        };
        h.probing = lease.probe;
        Some(lease)
    }
    async fn endpoint(&self) -> Result<pool::Pool, Failure> {
        if self.addresses.lock().unwrap().expires <= Instant::now() {
            let permit = self
                .refresh
                .acquire()
                .await
                .map_err(|_| Failure::Unavailable)?;
            if self.addresses.lock().unwrap().expires <= Instant::now() {
                let name = self.uri.host().unwrap().trim_matches(['[', ']']);
                let now = Instant::now();
                let result = if let Ok(ip) = name.parse::<IpAddr>() {
                    Some((vec![ip], now + Duration::from_secs(3600)))
                } else {
                    match self.transport.dns.lookup_ip(format!("{name}.")).await {
                        Ok(r) => Some((
                            r.iter().collect(),
                            r.valid_until().max(now + Duration::from_secs(1)),
                        )),
                        Err(e) if e.is_nx_domain() || e.is_no_records_found() => {
                            Some((vec![], now + Duration::from_secs(1)))
                        }
                        Err(_) => None,
                    }
                };
                let mut state = self.addresses.lock().unwrap();
                if let Some((ips, expires)) = result {
                    let port = self.uri.port_u16().unwrap();
                    let mut eligible: Vec<_> = ips
                        .into_iter()
                        .map(|ip| SocketAddr::new(ip.to_canonical(), port))
                        .collect();
                    eligible.sort_unstable();
                    eligible.dedup();
                    let total = eligible.len();
                    eligible.retain(|addr| self.transport.settings.permits(*addr));
                    state.denied = eligible.len() != total;
                    state
                        .pools
                        .retain(|addr, _| eligible.binary_search(addr).is_ok());
                    state.eligible = eligible;
                    state.expires = expires;
                    state.stale = expires + Duration::from_secs(10);
                } else {
                    state.expires = now + Duration::from_secs(1);
                    if now >= state.stale {
                        state.eligible.clear();
                        state.pools.clear();
                    }
                }
            }
            drop(permit);
        }
        let mut state = self.addresses.lock().unwrap();
        if state.eligible.is_empty() || state.stale <= Instant::now() {
            return Err(Failure::Unavailable);
        }
        let addr = state.eligible[state.next % state.eligible.len()];
        state.next = state.next.wrapping_add(1);
        // A large DNS answer should not allocate a client per unused address.
        Ok(state
            .pools
            .entry(addr)
            .or_insert_with(|| pool::Pool::new(addr, &self.transport, self.connect))
            .clone())
    }
}

pub struct Group {
    targets: Vec<Arc<Origin>>,
    next: AtomicUsize,
    retry: Retry,
    read_timeout: Option<Duration>,
}
pub enum Failure {
    Upload,
    ClientTimeout,
    Unavailable,
    Connect,
    Protocol,
    Timeout,
}
impl Failure {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Upload => StatusCode::BAD_REQUEST,
            Self::ClientTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}

const RESPONSE_HEADERS: Duration = Duration::from_secs(30);
const BODY_IDLE: Duration = Duration::from_secs(90);

#[derive(Clone, Copy)]
enum Phase {
    Reading,
    Forwarding,
    Headers,
}

pub struct Upload {
    phase: watch::Sender<(Phase, Timer)>,
    retired: oneshot::Receiver<()>,
    header_timeout: Duration,
}
impl Upload {
    pub fn poll_open(&mut self, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        // A final response stops further reads. Failing the body before the
        // response lease drops would also truncate the response on HTTP/1.
        if Pin::new(&mut self.retired).poll(cx).is_ready() {
            Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()))
        } else if self.phase.is_closed() {
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }

    pub fn waiting(&self) {
        self.phase.send_if_modified(|(phase, until)| {
            if matches!(phase, Phase::Forwarding) {
                *phase = Phase::Reading;
                *until = Timer::now() + BODY_IDLE;
                true
            } else {
                false
            }
        });
    }

    pub fn progress(&self) {
        self.phase
            .send_replace((Phase::Forwarding, Timer::now() + BODY_IDLE));
    }

    pub fn complete(&self) {
        self.phase
            .send_replace((Phase::Headers, Timer::now() + self.header_timeout));
    }
}

pub struct Deadline {
    headers: Timer,
    upload: Option<watch::Receiver<(Phase, Timer)>>,
    retire: Option<oneshot::Sender<()>>,
}
impl Deadline {
    fn new(empty: bool, header_timeout: Duration) -> (Self, Option<Upload>) {
        let mut deadline = Self {
            headers: Timer::now() + header_timeout,
            upload: None,
            retire: None,
        };
        let upload = (!empty).then(|| {
            let (phase, rx) = watch::channel((Phase::Forwarding, Timer::now() + BODY_IDLE));
            let (retire, retired) = oneshot::channel();
            deadline.upload = Some(rx);
            deadline.retire = Some(retire);
            Upload {
                phase,
                retired,
                header_timeout,
            }
        });
        (deadline, upload)
    }

    async fn expired(&mut self) -> Failure {
        let Some(rx) = &mut self.upload else {
            // Bodyless retries share the original response deadline.
            sleep_until(self.headers).await;
            return Failure::Timeout;
        };
        loop {
            let (phase, until) = *rx.borrow_and_update();
            if matches!(phase, Phase::Headers) {
                sleep_until(until).await;
                return Failure::Timeout;
            }
            match timeout_at(until, rx.changed()).await {
                Ok(Ok(())) => continue,
                Ok(Err(_)) => sleep_until(until).await,
                Err(_) => {}
            }
            return match phase {
                Phase::Reading => Failure::ClientTimeout,
                _ => Failure::Timeout,
            };
        }
    }
}

#[derive(Default)]
pub struct Registry(BTreeMap<(String, String, u64), Arc<Origin>>);
impl Registry {
    pub fn group(
        &mut self,
        prior: &Self,
        identity: &str,
        route: &Route,
        transport: &Arc<Transport>,
    ) -> Arc<Group> {
        let targets = route
            .upstreams
            .iter()
            .map(|url| {
                let key = (identity.to_owned(), url.clone(), route.connect_timeout_ms);
                self.0
                    .entry(key.clone())
                    .or_insert_with(|| {
                        prior.0.get(&key).cloned().unwrap_or_else(|| {
                            let now = Instant::now();
                            Arc::new(Origin {
                                uri: url.parse().expect("compiled URL"),
                                transport: transport.clone(),
                                connect: Duration::from_millis(route.connect_timeout_ms),
                                slots: Arc::new(Semaphore::new(config::PER_ORIGIN)),
                                refresh: Arc::new(Semaphore::new(1)),
                                health: Arc::default(),
                                addresses: Mutex::new(Addresses {
                                    expires: now,
                                    stale: now,
                                    eligible: Vec::new(),
                                    pools: BTreeMap::new(),
                                    next: 0,
                                    denied: false,
                                }),
                            })
                        })
                    })
                    .clone()
            })
            .collect();
        Arc::new(Group {
            targets,
            next: AtomicUsize::new(0),
            retry: route.retry,
            read_timeout: route.read_timeout_ms.map(Duration::from_millis),
        })
    }
}
impl Group {
    pub fn deadline(&self, empty: bool) -> (Deadline, Option<Upload>) {
        Deadline::new(empty, self.read_timeout.unwrap_or(RESPONSE_HEADERS))
    }

    pub fn response_idle(&self) -> Duration {
        self.read_timeout.unwrap_or(BODY_IDLE)
    }

    pub fn status(&self) -> Vec<serde_json::Value> {
        self.targets.iter().map(|target|{
            let h=target.health.lock().unwrap();
            let addresses=target.addresses.lock().unwrap();
            serde_json::json!({
                "origin":target.uri.to_string(), "failures":h.failures,
                "cooldown_ms":h.until.map(|t|t.saturating_duration_since(Instant::now()).as_millis()),
                "active":config::PER_ORIGIN-target.slots.available_permits(),
                "addresses":addresses.eligible.len(), "policy_denied":addresses.denied,
                "probe_in_flight":h.probing
            })
        }).collect()
    }
    pub async fn send(
        &self,
        req: Request<Payload>,
        allow_retry: bool,
        mut deadline: Deadline,
    ) -> Result<(Response<Incoming>, Lease), Failure> {
        let retry = self.retry == Retry::ConnectOnce
            && allow_retry
            && matches!(*req.method(), hyper::Method::GET | hyper::Method::HEAD)
            && deadline.upload.is_none();
        let start = self.next.fetch_add(1, Relaxed);
        let (parts, body) = req.into_parts();
        let mut body = Some(body);
        let mut failure = Failure::Unavailable;
        for i in 0..self.targets.len() {
            let target = &self.targets[start.wrapping_add(i) % self.targets.len()];
            let Some(mut lease) = target.lease() else {
                continue;
            };
            target.transport.metrics.attempts.fetch_add(1, Relaxed);
            let first = body.is_some();
            let mut outgoing =
                Request::from_parts(parts.clone(), body.take().unwrap_or_else(empty));
            let mut uri = target.uri.clone().into_parts();
            uri.path_and_query = parts.uri.path_and_query().cloned();
            *outgoing.uri_mut() = Uri::from_parts(uri).map_err(|_| Failure::Protocol)?;
            let attempt = async {
                let pool = tokio::time::timeout(target.connect, target.endpoint())
                    .await
                    .map_err(|_| Failure::Timeout)??;
                pool.send(outgoing).await
            };
            let result = tokio::select! {
                biased;
                result = attempt => result,
                failure = deadline.expired() => Err(failure),
            };
            match result {
                Ok(resp) => {
                    lease._upload = deadline.retire;
                    return Ok((resp, lease));
                }
                Err(e) => {
                    if !matches!(
                        e,
                        Failure::Unavailable | Failure::Upload | Failure::ClientTimeout
                    ) {
                        lease.finish(false);
                    }
                    if !(retry && first && matches!(e, Failure::Connect)) {
                        return Err(e);
                    }
                    failure = e;
                }
            }
        }
        Err(failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{advance, timeout};

    #[tokio::test(start_paused = true)]
    async fn bodyless_attempts_share_one_deadline() {
        let (mut deadline, upload) = Deadline::new(true, RESPONSE_HEADERS);
        assert!(upload.is_none());
        advance(Duration::from_secs(20)).await;
        let remaining = timeout(Duration::from_secs(11), deadline.expired()).await;
        assert!(matches!(remaining, Ok(Failure::Timeout)));
    }

    #[tokio::test(start_paused = true)]
    async fn response_budget_starts_after_the_last_frame() {
        let (mut deadline, upload) = Deadline::new(false, RESPONSE_HEADERS);
        let upload = upload.unwrap();
        let (_, failure) = tokio::join!(
            async {
                for _ in 0..3 {
                    upload.waiting();
                    tokio::time::sleep(Duration::from_secs(70)).await;
                    upload.progress();
                }
                upload.complete();
            },
            deadline.expired()
        );
        assert!(matches!(failure, Failure::Timeout));
        let (_, end) = *upload.phase.borrow();
        assert!(Timer::now() >= end && Timer::now() - end < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_polls_are_not_progress() {
        let (mut deadline, upload) = Deadline::new(false, RESPONSE_HEADERS);
        let upload = upload.unwrap();
        upload.waiting();
        advance(Duration::from_secs(80)).await;
        upload.waiting();
        let remaining = timeout(Duration::from_secs(11), deadline.expired()).await;
        assert!(matches!(remaining, Ok(Failure::ClientTimeout)));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_consumer_is_an_upstream_timeout() {
        let (mut deadline, upload) = Deadline::new(false, RESPONSE_HEADERS);
        let upload = upload.unwrap();
        upload.waiting();
        advance(Duration::from_secs(80)).await;
        upload.progress();
        let start = Timer::now();
        assert!(matches!(deadline.expired().await, Failure::Timeout));
        assert!(Timer::now() - start >= BODY_IDLE);
    }
}
