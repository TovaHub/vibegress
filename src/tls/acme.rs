use super::{Bundle, Challenge};
use crate::{
    config::Settings,
    store::{self, now},
};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, header::RETRY_AFTER};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, CertificateIdentifier, ChallengeType,
    Error, HttpClient, Identifier, Key, NewOrder, OrderStatus,
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, mpsc},
    task::block_in_place,
    time::{sleep, timeout},
};

type CaClient = Client<hyper_rustls::HttpsConnector<HttpConnector>, BodyWrapper<Bytes>>;
struct Http {
    client: CaClient,
    retry: Arc<AtomicU64>,
}
impl HttpClient for Http {
    fn request(
        &self,
        req: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, Error>> + Send>> {
        let client = self.client.clone();
        let retry = self.retry.clone();
        Box::pin(async move {
            let operation = async {
                let response = client
                    .request(req)
                    .await
                    .map_err(|e| Error::Other(Box::new(e)))?;
                let (parts, body) = response.into_parts();
                if !parts.status.is_success()
                    && let Some(hint) = parts.headers.get(RETRY_AFTER).and_then(|h| h.to_str().ok())
                {
                    let when = hint
                        .parse::<u64>()
                        .map(|s| now().saturating_add(s))
                        .ok()
                        .or_else(|| {
                            httpdate::parse_http_date(hint)
                                .ok()?
                                .duration_since(UNIX_EPOCH)
                                .ok()
                                .map(|v| v.as_secs())
                        });
                    if let Some(seconds) = when {
                        retry.fetch_max(seconds, Relaxed);
                    }
                }
                let data = Limited::new(body, 512 * 1024)
                    .collect()
                    .await
                    .map_err(Error::Other)?
                    .to_bytes();
                Ok(BytesResponse::from(hyper::Response::from_parts(
                    parts,
                    http_body_util::Full::new(data),
                )))
            };
            timeout(Duration::from_secs(12), operation)
                .await
                .map_err(|e| Error::Other(Box::new(e)))?
        })
    }
}

#[derive(Clone)]
pub struct Issuer {
    client: CaClient,
    account_dir: PathBuf,
    registration: Arc<Semaphore>,
    settings: Arc<Settings>,
}
#[derive(Serialize, Deserialize)]
struct Registration {
    directory: String,
    key: Vec<u8>,
    id: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Pending {
    policy: String,
    account: String,
    previous: Option<String>,
    url: Option<String>,
    key: String,
    csr: Vec<u8>,
    attempts: u32,
    retry: u64,
}

pub struct Job {
    pub host: String,
    pub identity: String,
    pub dir: PathBuf,
    pub previous: Option<Arc<super::Certificate>>,
    pub base_bundle: Option<String>,
    pub guidance: bool,
}
pub struct Event {
    pub identity: String,
    pub previous: Option<String>,
    pub result: Update,
}
pub enum Update {
    Token(Challenge),
    Issued(Bundle),
    Window(u64, u64, u64),
    Failure {
        retry: u64,
        reason: &'static str,
        guidance: bool,
    },
}
impl Job {
    fn event(&self, result: Update) -> Event {
        Event {
            identity: self.identity.clone(),
            previous: self.base_bundle.clone(),
            result,
        }
    }
}
impl Issuer {
    pub fn new(settings: Arc<Settings>, state: &Path, client: rustls::ClientConfig) -> Self {
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(client)
            .https_only()
            .enable_http1()
            .build();
        Self {
            settings,
            client: Client::builder(TokioExecutor::new())
                .retry_canceled_requests(false)
                .pool_max_idle_per_host(0)
                .build(connector),
            registration: Arc::new(Semaphore::new(1)),
            account_dir: state.to_owned(),
        }
    }
    async fn account(&self, retry: Arc<AtomicU64>) -> Result<Account> {
        let directory = self
            .settings
            .directory
            .clone()
            .context("missing directory")?;
        let path = self
            .account_dir
            .join(format!("account-{}", store::digest(directory.as_bytes())));
        let builder = || {
            Account::builder_with_http(Box::new(Http {
                client: self.client.clone(),
                retry: retry.clone(),
            }))
        };
        let guard = self.registration.acquire().await?;
        let existing = block_in_place(|| path.try_exists())?;
        let mut registration: Registration = if existing {
            block_in_place(|| store::load(&path))?
        } else {
            let (_, key) = Key::generate_pkcs8()?;
            let reg = Registration {
                directory: directory.clone(),
                key: key.secret_pkcs8_der().to_vec(),
                id: None,
            };
            block_in_place(|| store::save(&path, &reg))?;
            reg
        };
        ensure!(registration.directory == directory, "issuer changed");
        let key = PrivatePkcs8KeyDer::from(registration.key.as_slice());
        if let Some(id) = registration.id {
            drop(guard);
            return Ok(builder().from_parts(id, key, directory).await?);
        }
        let pair = || -> Result<_> {
            Ok((
                Key::from_pkcs8_der(key.clone_key())?,
                key.clone_key().into(),
            ))
        };
        let account = if existing {
            match builder().from_key(pair()?, directory.clone()).await {
                Ok((a, _)) => a,
                Err(Error::Api(p))
                    if p.r#type.as_deref()
                        == Some("urn:ietf:params:acme:error:accountDoesNotExist") =>
                {
                    builder().create_from_key(pair()?, directory).await?.0
                }
                Err(e) => return Err(e.into()),
            }
        } else {
            builder().create_from_key(pair()?, directory).await?.0
        };
        registration.id = Some(account.id().to_string());
        block_in_place(|| store::save(&path, &registration))?;
        Ok(account)
    }
    pub async fn run(self, job: Job, send: mpsc::Sender<Event>) {
        let retry = Arc::new(AtomicU64::new(0));
        let pending = job.dir.join("pending");
        let outcome = timeout(Duration::from_secs(120), async {
            let account = self.account(retry.clone()).await?;
            if job.guidance {
                let cert = job.previous.as_ref().context("missing predecessor")?;
                let (info, delay) = account
                    .renewal_info(
                        &CertificateIdentifier::try_from(&cert.leaf).map_err(anyhow::Error::msg)?,
                    )
                    .await?;
                let window = info.suggested_window;
                let start = u64::try_from(window.start.unix_timestamp())?;
                let end = u64::try_from(window.end.unix_timestamp())?;
                ensure!(
                    end > start && start < cert.expires,
                    "invalid renewal window"
                );
                return Ok(Update::Window(
                    start,
                    end.min(cert.expires),
                    delay.as_secs().clamp(60, 86400),
                ));
            }
            self.issue(&account, &job, &pending, &send).await
        })
        .await;
        let update = match outcome {
            Ok(Ok(update)) => update,
            other => {
                let mut deadline = retry.load(Relaxed).max(now() + 30);
                let mut reason = if other.is_err() {
                    "issuer_timeout"
                } else if retry.load(Relaxed) > now() {
                    "issuer_backoff"
                } else {
                    "issuer_failed"
                };
                if !job.guidance
                    && let Ok(p) = block_in_place(|| store::load::<Pending>(&pending))
                    && p.url.is_none()
                {
                    deadline = deadline.max(p.retry);
                    reason = "order_uncertain";
                }
                Update::Failure {
                    retry: deadline,
                    reason,
                    guidance: job.guidance,
                }
            }
        };
        let _ = send.send(job.event(update)).await;
    }

    async fn issue(
        &self,
        account: &Account,
        job: &Job,
        path: &Path,
        send: &mpsc::Sender<Event>,
    ) -> Result<Update> {
        let previous = job.base_bundle.clone();
        let pending: Option<Pending> = block_in_place(|| -> Result<_> {
            if path.try_exists()? {
                Ok(Some(store::load(path)?))
            } else {
                Ok(None)
            }
        })?;
        // The manifest may have committed immediately before a crash prevented cleanup.
        let mut saved = if let Some(saved) = pending.filter(|p| p.previous == previous) {
            saved
        } else {
            let key = rcgen::KeyPair::generate()?;
            let params = rcgen::CertificateParams::new(vec![job.host.clone()])?;
            let csr = params.serialize_request(&key)?;
            Pending {
                policy: job.identity.clone(),
                account: account.id().into(),
                previous,
                url: None,
                key: key.serialize_pem(),
                csr: csr.der().to_vec(),
                attempts: 0,
                retry: 0,
            }
        };
        ensure!(
            saved.policy == job.identity && saved.account == account.id(),
            "pending order policy mismatch"
        );
        let mut order = if let Some(url) = &saved.url {
            account.order(url.clone()).await?
        } else {
            ensure!(
                saved.attempts < 3 && now() >= saved.retry,
                "new order outcome uncertain"
            );
            saved.attempts += 1;
            saved.retry = now() + 60 * saved.attempts as u64;
            block_in_place(|| store::save(path, &saved))?;
            let ids = [Identifier::Dns(job.host.clone())];
            let mut request = NewOrder::new(&ids);
            if let Some(old) = &job.previous
                && let Ok(id) = CertificateIdentifier::try_from(&old.leaf)
            {
                request = request.replaces(id);
            }
            let result = match account.new_order(&request).await {
                Err(Error::Unsupported(_)) => account.new_order(&NewOrder::new(&ids)).await,
                other => other,
            };
            if matches!(result, Err(Error::Api(_))) {
                block_in_place(|| std::fs::remove_file(path))?;
            }
            let order = result?;
            saved.url = Some(order.url().into());
            block_in_place(|| store::save(path, &saved))?;
            order
        };
        let mut notified = false;
        let mut submitted = false;
        loop {
            match order.state().status {
                OrderStatus::Pending if !notified => {
                    let mut authorizations = order.authorizations();
                    while let Some(auth) = authorizations.next().await {
                        let mut auth = auth?;
                        if auth.status == AuthorizationStatus::Valid {
                            continue;
                        }
                        let mut challenge = auth
                            .challenge(ChallengeType::Http01)
                            .context("HTTP-01 unavailable")?;
                        let entry = Challenge {
                            token: challenge.token.clone(),
                            answer: challenge.key_authorization().as_str().to_owned(),
                            expires: now() + 120,
                        };
                        ensure!(
                            entry
                                .token
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                            "invalid token"
                        );
                        send.send(job.event(Update::Token(entry.clone())))
                            .await
                            .map_err(|_| anyhow::anyhow!("writer stopped"))?;
                        let mut endpoints = self.settings.endpoint.clone();
                        if endpoints.is_empty() {
                            let mut addr = self.settings.http;
                            if addr.ip().is_unspecified() {
                                addr.set_ip(if addr.is_ipv4() {
                                    std::net::Ipv4Addr::LOCALHOST.into()
                                } else {
                                    std::net::Ipv6Addr::LOCALHOST.into()
                                });
                            }
                            endpoints.push(addr);
                        }
                        for endpoint in endpoints {
                            while !matches!(
                                timeout(Duration::from_secs(2), probe(endpoint, &job.host, &entry))
                                    .await,
                                Ok(Ok(()))
                            ) {
                                sleep(Duration::from_millis(200)).await;
                            }
                        }
                        challenge.set_ready().await?;
                    }
                    notified = true;
                }
                OrderStatus::Ready if !submitted => {
                    order.finalize_csr(&saved.csr).await?;
                    submitted = true;
                }
                OrderStatus::Valid => {
                    let chain = order.certificate().await?.context("no certificate")?;
                    return Ok(Update::Issued(Bundle {
                        chain,
                        key: saved.key,
                    }));
                }
                OrderStatus::Invalid => {
                    block_in_place(|| std::fs::remove_file(path))?;
                    bail!("order invalid")
                }
                _ => {}
            }
            sleep(Duration::from_secs(1)).await;
            order.refresh().await?;
        }
    }
}

async fn probe(addr: std::net::SocketAddr, host: &str, challenge: &Challenge) -> Result<()> {
    let socket = tokio::net::TcpStream::connect(addr).await?;
    let (mut client, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(socket)).await?;
    let mut drivers = tokio::task::JoinSet::new();
    drivers.spawn(conn);
    let request = Request::builder()
        .uri(format!("/.well-known/acme-challenge/{}", challenge.token))
        .header("host", host)
        .header("connection", "close")
        .body(Empty::<Bytes>::new())?;
    let resp = client.send_request(request).await?;
    ensure!(resp.status() == 200, "challenge pending");
    let data = Limited::new(resp.into_body(), 4096)
        .collect()
        .await
        .map_err(anyhow::Error::from_boxed)?
        .to_bytes();

    ensure!(data == challenge.answer, "challenge mismatch");
    Ok(())
}
