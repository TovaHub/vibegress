mod acme;
use crate::{
    config::{Document, Https, Role, Settings},
    replication::{self, Snapshot},
    store::{self, now},
};
use anyhow::{Context, Result, ensure};
use rustls::{
    RootCertStore, ServerConfig,
    client::{WebPkiServerVerifier, danger::ServerCertVerifier},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
    sign::{CertifiedKey, SingleCertAndKey},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::mpsc;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    chain: String,
    key: String,
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    token: String,
    answer: String,
    expires: u64,
}

impl Challenge {
    pub fn response(&self, token: &str) -> Option<String> {
        (self.expires > now() && self.token == token).then(|| self.answer.clone())
    }
}

pub struct Certificate {
    pub config: Arc<ServerConfig>,
    leaf: CertificateDer<'static>,
    pub fingerprint: String,
    starts: u64,
    expires: u64,
}
impl Certificate {
    pub fn valid(&self) -> bool {
        (self.starts..self.expires).contains(&now())
    }
}

pub fn roots(settings: &Settings) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    if let Some(path) = &settings.ca {
        for cert in CertificateDer::pem_slice_iter(&store::read(path)?) {
            roots.add(cert?)?;
        }
        ensure!(!roots.is_empty(), "empty trust file");
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    Ok(roots)
}

fn validate(host: &str, bundle: &Bundle, verifier: &WebPkiServerVerifier) -> Result<Certificate> {
    let chain =
        CertificateDer::pem_slice_iter(bundle.chain.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    let leaf = chain.first().context("empty chain")?.clone();
    let key = PrivateKeyDer::from_pem_slice(bundle.key.as_bytes())?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let pair = CertifiedKey::from_der(chain, key, &provider)?;
    pair.keys_match()?;
    let name = host.replacen("*.", "wildcard-check.", 1);
    verifier.verify_server_cert(
        &leaf,
        &pair.cert[1..],
        &ServerName::try_from(name)?,
        &[],
        UnixTime::now(),
    )?;
    let (_, parsed) = x509_parser::parse_x509_certificate(&leaf)
        .map_err(|_| anyhow::anyhow!("malformed certificate"))?;
    let names = parsed
        .subject_alternative_name()?
        .context("missing names")?;
    ensure!(names.value.general_names.iter().any(|n|matches!(n,x509_parser::extensions::GeneralName::DNSName(d) if d.eq_ignore_ascii_case(host))),"wrong certificate identity");
    let starts = parsed.validity().not_before.timestamp().max(0) as u64;
    let expires = parsed.validity().not_after.timestamp().max(0) as u64;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(pair)));
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    Ok(Certificate {
        config: Arc::new(config),
        fingerprint: store::digest(&leaf),
        leaf,
        starts,
        expires,
    })
}

fn sample(start: u64, end: u64) -> u64 {
    if start >= end {
        return start;
    }
    let span = end - start;
    loop {
        let mut bytes = [0; 8];
        aws_lc_rs::rand::fill(&mut bytes).expect("random source");
        let n = u64::from_ne_bytes(bytes);
        if n < u64::MAX - u64::MAX % span {
            return start + n % span;
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
struct Manifest {
    bundle: Option<String>,
    renew: u64,
    check: u64,
    window: Option<(u64, u64)>,
    retry: u64,
    error: Option<String>,
    serial: u64,
    blocked: Option<String>,
    removed: bool,
}
struct Slot {
    host: String,
    policy: String,
    identity: String,
    dir: PathBuf,
    mode: Https,
    manifest: Manifest,
    cert: Option<Arc<Certificate>>,
    token: Option<Challenge>,
    job: Option<tokio::task::JoinHandle<()>>,
    export: bool,
    next_poll: u64,
    lag: bool,
}
impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(task) = &self.job {
            task.abort();
        }
    }
}
impl Slot {
    fn bundle(&self) -> Result<Option<Bundle>> {
        self.manifest
            .bundle
            .as_ref()
            .map(|digest| {
                ensure!(
                    digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()),
                    "bad bundle ID"
                );
                let data = store::read(&self.dir.join(digest))?;
                ensure!(store::digest(&data) == *digest, "corrupt bundle");
                Ok(serde_json::from_slice(&data)?)
            })
            .transpose()
    }
    fn commit(&mut self, new: Manifest) -> Result<()> {
        store::save(&self.dir.join("manifest"), &new)?;
        self.manifest = new;
        Ok(())
    }
    fn install(
        &mut self,
        bundle: Bundle,
        verifier: &WebPkiServerVerifier,
        state: &Path,
        mut manifest: Manifest,
    ) -> Result<()> {
        let cert = validate(&self.host, &bundle, verifier)?;
        ensure!(
            !state
                .join(format!("blocked-{}", cert.fingerprint))
                .try_exists()?
                && manifest.blocked.as_ref() != Some(&cert.fingerprint),
            "blocked certificate"
        );
        let digest = store::digest(&serde_json::to_vec(&bundle)?);
        if self.manifest.bundle.as_ref() != Some(&digest) {
            store::save(&self.dir.join(&digest), &bundle)?;
            let lifetime = cert.expires - cert.starts;
            manifest.renew = cert.starts + sample(lifetime * 60 / 100, lifetime * 70 / 100);
            manifest.check = now() + 2;
            manifest.window = None;
            manifest.retry = 0;
            manifest.error = None;
            manifest.bundle = Some(digest);
            manifest.removed = false;
        }
        self.commit(manifest)?;
        self.cert = Some(Arc::new(cert));
        Ok(())
    }
    fn export(&mut self, state: &Path) -> Result<()> {
        let dir = state.join("outbox");
        store::private(&dir)?;
        let mut next = self.manifest.clone();
        next.serial += 1;
        self.commit(next)?;
        let snapshot = Snapshot {
            policy: self.policy.clone(),
            generation: self.manifest.serial,
            bundle: self.bundle()?,
            challenge: self.token.clone(),
            blocked: self.manifest.blocked.clone(),
            removed: self.manifest.removed,
        };
        replication::publish(&dir, &snapshot)?;
        self.export = false;
        Ok(())
    }
    fn import(&mut self, state: &Path, verifier: &WebPkiServerVerifier) -> Result<()> {
        let snapshot = replication::read(&state.join("inbox"), &self.policy)?;
        ensure!(
            snapshot.generation >= self.manifest.serial,
            "stale generation"
        );
        if snapshot.generation == self.manifest.serial {
            self.token = snapshot
                .challenge
                .filter(|c| c.expires > now() && !self.manifest.removed);
            return Ok(());
        }
        let mut next = self.manifest.clone();
        next.serial = snapshot.generation;
        next.blocked = snapshot.blocked;
        next.removed = snapshot.removed;
        if let Some(blocked) = &next.blocked {
            ensure!(
                blocked.len() == 64 && blocked.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid block"
            );
            store::save(&state.join(format!("blocked-{blocked}")), &true)?;
            if self
                .cert
                .as_ref()
                .is_some_and(|c| &c.fingerprint == blocked)
            {
                self.cert = None;
            }
        }
        if let Some(bundle) = snapshot.bundle.filter(|_| !next.removed) {
            self.install(bundle, verifier, state, next)?;
        } else {
            next.bundle = None;
            self.commit(next)?;
            self.cert = None;
        }
        self.token = snapshot
            .challenge
            .filter(|t| t.expires > now() && !self.manifest.removed);
        Ok(())
    }
}

pub struct Engine {
    settings: Arc<Settings>,
    state: PathBuf,
    verifier: Arc<WebPkiServerVerifier>,
    issuer: acme::Issuer,
    slots: BTreeMap<String, Slot>,
    unavailable: BTreeMap<String, String>,
    events: mpsc::Receiver<acme::Event>,
    sender: mpsc::Sender<acme::Event>,
}
impl Engine {
    pub fn new(settings: Arc<Settings>, state: PathBuf, roots: RootCertStore) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
                .build()?;
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let issuer = acme::Issuer::new(settings.clone(), &state, client);
        let (sender, events) = mpsc::channel(32);
        Ok(Self {
            settings,
            state,
            verifier,
            issuer,
            slots: BTreeMap::new(),
            unavailable: BTreeMap::new(),
            events,
            sender,
        })
    }
    fn slot(&self, host: &str, binding: &str, mode: Https) -> Result<Slot> {
        let policy = store::digest(&serde_json::to_vec(&(
            host,
            mode,
            &self.settings.deployment,
            &self.settings.directory,
            "p256-v1",
        ))?);
        let identity = store::digest(&serde_json::to_vec(&(
            binding,
            &policy,
            self.settings.role,
        ))?);
        // Never let an old inbox grant a new local incarnation access to a key.
        if self.settings.role != Role::Single && mode == Https::Auto {
            let assignment = self.state.join(format!("assignment-{policy}"));
            if assignment.try_exists()? {
                ensure!(
                    store::load::<String>(&assignment)? == binding,
                    "rotate the deployment epoch for a reassigned site"
                );
            } else {
                store::save(&assignment, &binding)?;
            }
        }
        let dir = self.state.join(&identity);
        store::private(&dir)?;
        let path = dir.join("manifest");
        let manifest = if path.try_exists()? {
            store::load(&path)?
        } else {
            Manifest::default()
        };
        let mut slot = Slot {
            identity,
            policy,
            host: host.into(),
            mode,
            dir,
            manifest,
            cert: None,
            token: None,
            job: None,
            export: true,
            next_poll: 0,
            lag: false,
        };
        if let Some(bundle) = slot.bundle()? {
            match validate(host, &bundle, &self.verifier) {
                Ok(cert)
                    if !self
                        .state
                        .join(format!("blocked-{}", cert.fingerprint))
                        .try_exists()? =>
                {
                    slot.cert = Some(Arc::new(cert));
                }
                _ => {
                    slot.manifest.error = Some("invalid_stored_pair".into());
                }
            }
        }
        Ok(slot)
    }
    pub fn block(&mut self, host: &str, fingerprint: &str) -> Result<()> {
        let slot = self
            .slots
            .values_mut()
            .find(|s| s.host == host)
            .context("unknown binding")?;
        ensure!(
            slot.cert
                .as_ref()
                .is_some_and(|c| c.fingerprint == fingerprint),
            "certificate changed"
        );
        store::save(&self.state.join(format!("blocked-{fingerprint}")), &true)?;
        if let Some(task) = slot.job.take() {
            task.abort();
        }
        slot.cert = None;
        slot.token = None;
        slot.export = true;
        let mut next = slot.manifest.clone();
        next.blocked = Some(fingerprint.into());
        next.bundle = None;
        next.retry = 0;
        slot.commit(next)
    }
    pub fn status(&self, id: &str) -> serde_json::Value {
        if let Some(err) = self.unavailable.get(id) {
            return serde_json::json!({"state":"pending","error":err});
        }
        let Some(s) = self.slots.get(id) else {
            return serde_json::Value::Null;
        };
        let ready = s.cert.as_ref().is_some_and(|c| c.valid());
        serde_json::json!({
            "state":if !ready{"pending"}else if s.manifest.error.is_some(){"degraded"}else{"ready"},
            "fingerprint":s.cert.as_ref().map(|c|&c.fingerprint),
            "expires":s.cert.as_ref().map(|c|c.expires),
            "error":s.manifest.error,"retry_at":s.manifest.retry,"renew_at":s.manifest.renew,
            "ari_check":s.manifest.check,"policy":s.policy,"generation":s.manifest.serial,
            "replication_degraded":s.lag,"working":s.job.is_some()
        })
    }

    pub fn serving(&self, id: &str) -> (Option<&Arc<Certificate>>, Option<&Challenge>) {
        match self.slots.get(id) {
            Some(s) => (
                s.cert.as_ref().filter(|c| c.valid()),
                s.token.as_ref().filter(|t| t.expires > now()),
            ),
            None => (None, None),
        }
    }

    pub fn tick(&mut self, doc: &Document, bindings: &BTreeMap<String, String>) {
        self.unavailable
            .retain(|id, _| bindings.values().any(|current| id == current));
        let role = self.settings.role;
        let mut budget =
            8usize.saturating_sub(self.slots.values().filter(|s| s.job.is_some()).count());
        self.slots.retain(|id, slot| {
            if bindings.get(&slot.host) == Some(id) {
                return true;
            }
            if let Some(task) = slot.job.take() {
                task.abort();
            }
            if role == Role::Issuer && slot.mode == Https::Auto {
                slot.token = None;
                slot.manifest.bundle = None;
                slot.manifest.removed = true;
                if slot.export(&self.state).is_err() {
                    return true;
                }
            }
            false
        });
        while let Ok(event) = self.events.try_recv() {
            let Some(s) = self
                .slots
                .values_mut()
                .find(|s| s.identity == event.identity && s.job.is_some())
            else {
                continue;
            };
            if event.previous != s.manifest.bundle {
                continue;
            }
            if let acme::Update::Token(token) = event.result {
                s.token = Some(token);
                s.export = true;
                continue;
            }
            s.job = None;
            if s.token.take().is_some() {
                s.export = true;
            }
            let mut next = s.manifest.clone();
            let result = match event.result {
                acme::Update::Issued(bundle) => {
                    let result = s.install(bundle, &self.verifier, &self.state, next);
                    if result.is_ok() {
                        s.export = true;
                        let _ = std::fs::remove_file(s.dir.join("pending"));
                    }
                    result
                }
                acme::Update::Window(a, b, delay) => {
                    if next.window != Some((a, b)) {
                        next.window = Some((a, b));
                        next.renew = sample(a, b);
                    }
                    next.check = now() + delay;
                    s.commit(next)
                }
                acme::Update::Failure {
                    retry,
                    reason,
                    guidance,
                } => {
                    if guidance {
                        next.check = retry.max(now() + 3600);
                    } else {
                        next.retry = retry;
                        next.error = Some(reason.into());
                    }
                    s.commit(next)
                }
                _ => unreachable!(),
            };
            if result.is_err() {
                s.manifest.retry = now() + 60;
                s.manifest.error = Some("bundle_or_storage_invalid".into());
            }
        }
        for site in &doc.sites {
            let host = &site.host;
            let binding = &bindings[host];
            if !matches!(site.https, Https::Auto | Https::Provided) {
                continue;
            }
            if !self.slots.contains_key(binding) {
                match self.slot(host, binding, site.https) {
                    Ok(slot) => {
                        self.unavailable.remove(binding);
                        self.slots.insert(binding.clone(), slot);
                    }
                    Err(e) => {
                        self.unavailable.insert(binding.clone(), e.to_string());
                        continue;
                    }
                }
            }
            let slot = self.slots.get_mut(binding).unwrap();
            if slot.token.as_ref().is_some_and(|t| t.expires <= now()) {
                slot.token = None;
                slot.export = true;
            }
            if slot.next_poll <= now() {
                slot.next_poll = now() + 1;
                if site.https == Https::Provided {
                    let path = self.state.join("provided").join(host);
                    let update = (|| -> Result<()> {
                        let bundle = Bundle {
                            chain: String::from_utf8(store::read(&path.join("chain.pem"))?)?,
                            key: String::from_utf8(store::read(&path.join("key.pem"))?)?,
                        };
                        if slot.manifest.bundle.as_deref()
                            != Some(&store::digest(&serde_json::to_vec(&bundle)?))
                            || slot.cert.is_none()
                        {
                            slot.install(
                                bundle,
                                &self.verifier,
                                &self.state,
                                slot.manifest.clone(),
                            )?;
                        }
                        Ok(())
                    })();
                    slot.manifest.error = update.err().map(|_| "provided_pair_invalid".into());
                } else if role == Role::Follower {
                    let ack = self
                        .state
                        .join("inbox")
                        .join(format!("{}.ack", slot.policy));
                    slot.lag = slot.import(&self.state, &self.verifier).is_err()
                        || store::load::<(u64, u64)>(&ack).map_or(true, |(generation, at)| {
                            generation != slot.manifest.serial || at.saturating_add(120) < now()
                        });
                } else if budget > 0 && slot.job.is_none() && now() >= slot.manifest.retry {
                    let valid = slot.cert.as_ref().is_some_and(|c| c.valid());
                    let due = !valid || now() >= slot.manifest.renew;
                    if due || now() >= slot.manifest.check {
                        let job = acme::Job {
                            host: host.clone(),
                            identity: slot.identity.clone(),
                            dir: slot.dir.clone(),
                            previous: slot.cert.clone(),
                            base_bundle: slot.manifest.bundle.clone(),
                            guidance: !due,
                        };
                        slot.job = Some(tokio::spawn(
                            self.issuer.clone().run(job, self.sender.clone()),
                        ));
                        budget -= 1;
                    }
                }
            }
            if role == Role::Issuer && site.https == Https::Auto {
                if slot.export {
                    let _ = slot.export(&self.state);
                }
                let ack = self
                    .state
                    .join("outbox")
                    .join(format!("{}.ack", slot.policy));
                slot.lag = slot.export
                    || store::load::<(u64, u64)>(&ack).map_or(true, |(generation, at)| {
                        generation != slot.manifest.serial || at.saturating_add(120) < now()
                    });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renewal_window_is_half_open() {
        for _ in 0..1000 {
            assert!((100..110).contains(&sample(100, 110)))
        }
        assert_eq!(sample(9, 10), 9);
    }
}
