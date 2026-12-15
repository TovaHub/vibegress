use crate::{
    config::{Document, Settings},
    live::{Publisher, Route, Site, View},
    management::{Change, Command, Request, error},
    routing,
    store::{self, Record, Store},
    telemetry::Metrics,
    tls,
    upstream::{Registry, Transport},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

pub struct Message {
    pub uid: u32,
    pub request: Request,
    pub reply: oneshot::Sender<Value>,
}
pub enum Work {
    Request(Box<Message>),
    Tick,
    Stop,
}
struct Plan {
    owner: u32,
    base: String,
    doc: Document,
    expires: Instant,
}
pub struct Writer {
    settings: Arc<Settings>,
    instance: String,
    limits: Value,
    store: Store,
    plans: BTreeMap<String, Plan>,
    metrics: Arc<Metrics>,
    transport: Arc<Transport>,
    registry: Registry,
    tls: tls::Engine,
    live: Publisher,
}
impl Writer {
    pub fn new(
        store: Store,
        settings: Arc<Settings>,
        metrics: Arc<Metrics>,
        live: Publisher,
        limits: Value,
    ) -> Result<Self> {
        let roots = tls::roots(&settings)?;
        let tls = tls::Engine::new(settings.clone(), store.path.clone(), roots.clone())?;
        let transport = Transport::new(settings.clone(), roots, metrics.clone())?;
        let record = store.current();
        ensure!(
            record.doc.clone().compile(&settings)? == record.doc,
            "noncanonical stored configuration"
        );
        let mut writer = Self {
            settings,
            instance: store::id(),
            limits,
            store,
            plans: BTreeMap::new(),
            metrics,
            transport,
            registry: Registry::default(),
            tls,
            live,
        };
        let (view, registry) = writer.prepare(writer.store.current())?;
        writer.registry = registry;
        writer.live.publish(view);
        writer.tick();
        Ok(writer)
    }
    fn prepare(&self, record: &Record) -> Result<(Arc<View>, Registry)> {
        let prev = self.live.0.read();
        let mut registry = Registry::default();
        let mut sites = BTreeMap::new();
        for s in &record.doc.sites {
            let identity = record
                .bindings
                .get(&s.host)
                .context("missing binding")?
                .clone();
            let old = prev.sites.get(&s.host).filter(|o| o.identity == identity);
            let routes = s
                .routes
                .iter()
                .map(|r| {
                    let group = registry.group(&self.registry, &identity, r, &self.transport);
                    let error_page = r.error_page.clone().map(Arc::new);
                    let upstream_method = r.upstream_method.clone().map(Arc::new);
                    (
                        r.prefix.clone(),
                        Route {
                            label: format!("{identity}{}", r.prefix).into(),
                            strip_prefix: r.strip_prefix,
                            chunked_response: r.chunked_response,
                            cookie_fields: r.cookie_fields.clone().into(),
                            request_fields: r.request_fields.clone().into(),
                            group,
                            error_page,
                            upstream_method,
                            upgrade_protocol: r.upgrade_protocol.as_deref().map(|token| {
                                hyper::header::HeaderValue::try_from(token)
                                    .expect("compiled protocol")
                            }),
                        },
                    )
                })
                .collect();
            sites.insert(
                s.host.clone(),
                Site {
                    identity,
                    mode: s.https,
                    method_policy: s.method_policy,
                    routes,
                    certificate: old.and_then(|o| o.certificate.clone()),
                    challenge: old.and_then(|o| o.challenge.clone()),
                },
            );
        }
        Ok((
            Arc::new(View {
                revision: record.id.clone(),
                generation: prev.generation + 1,
                sites,
            }),
            registry,
        ))
    }
    fn tick(&mut self) {
        let current = self.store.current();
        self.tls.tick(&current.doc, &current.bindings);
        let live = self.live.0.read();
        let mut next = None;
        for (name, site) in &live.sites {
            let (cert, token) = self.tls.serving(&site.identity);
            if site.certificate.as_ref().map(|c| &c.fingerprint) != cert.map(|c| &c.fingerprint)
                || site.challenge.as_ref() != token
            {
                let view = next.get_or_insert_with(|| (*live).clone());
                let updated = view.sites.get_mut(name).expect("copied serving site");
                updated.certificate = cert.cloned();
                updated.challenge = token.cloned();
            }
        }
        if let Some(mut view) = next {
            view.generation += 1;
            self.live.publish(Arc::new(view));
        }
    }
    pub fn run(mut self, mut queue: mpsc::Receiver<Work>) -> Store {
        while let Some(work) = queue.blocking_recv() {
            match work {
                Work::Tick => self.tick(),
                Work::Stop => break,
                Work::Request(message) => {
                    let Message {
                        uid,
                        request,
                        reply,
                    } = *message;
                    let mut result = self
                        .handle(uid, request.command)
                        .unwrap_or_else(|e| error("invalid_input", &format!("{e:#}")));
                    result["request_id"] = json!(request.request_id);
                    result["version"] = json!(1);
                    result["active_revision"] = json!(self.store.current().id);
                    result["generation"] = json!(self.live.0.read().generation);
                    result["instance"] = json!(self.instance);
                    let _ = reply.send(result);
                }
            }
        }
        // The server keeps exclusive ownership through the last draining exchange.
        self.store
    }
    fn handle(&mut self, uid: u32, command: Command) -> Result<Value> {
        if self.store.uncertain && !matches!(command, Command::Status { .. }) {
            return Ok(error(
                "commit_uncertain",
                "stop and restart to reconcile durable state",
            ));
        }
        match command {
            Command::Status { host } => {
                let host = host.as_deref().map(routing::pattern).transpose()?;
                let view = self.live.0.read();
                let sites = self
                    .store
                    .current()
                    .doc
                    .sites
                    .iter()
                    .filter(|s| host.as_ref().is_none_or(|h| h == &s.host))
                    .map(|s| {
                        let current = &view.sites[&s.host];
                        let health = current
                            .routes
                            .iter()
                            .map(|(p, r)| (p, r.group.status()))
                            .collect::<BTreeMap<_, _>>();
                        json!({
                            "host": s.host, "https": s.https, "routes": s.routes,
                            "method_policy": s.method_policy,
                            "upstreams": health, "certificate": self.tls.status(&current.identity)
                        })
                    })
                    .collect::<Vec<_>>();
                let revisions = self.store.history.iter().map(|r| &r.id).collect::<Vec<_>>();
                Ok(json!({
                    "code": "ok", "revision": view.revision, "history": revisions,
                    "writer_ready": !self.store.uncertain, "committed": self.store.current().committed,
                    "sites": sites, "metrics": self.metrics.status(), "limits": self.limits,
                    "restart_settings": &*self.settings, "public_reachability": "unverified"
                }))
            }
            Command::Plan(change) => {
                self.plans.retain(|_, p| p.expires > Instant::now());
                if self.plans.len() >= crate::config::PLANS {
                    return Ok(error("busy", "pending plan limit reached"));
                }
                let current = self.store.current();
                let doc = match change {
                    Change::Import(d) => d,
                    Change::Rollback(id) => self
                        .store
                        .history
                        .iter()
                        .find(|r| r.id == id)
                        .context("revision not retained")?
                        .doc
                        .clone(),
                    Change::Edit(edit) => {
                        let mut d = current.doc.clone();
                        d.edit(edit)?;
                        d
                    }
                }
                .compile(&self.settings)?;
                let before = current
                    .doc
                    .sites
                    .iter()
                    .filter(|s| !doc.sites.contains(s))
                    .collect::<Vec<_>>();
                let after = doc
                    .sites
                    .iter()
                    .filter(|s| !current.doc.sites.contains(s))
                    .collect::<Vec<_>>();
                let id = store::id();
                let result = json!({
                    "code":"ok", "plan_id":id, "base_revision":current.id, "principal":uid,
                    "restart_settings": &*self.settings,"expires_in":self.settings.plan_seconds,
                    "before":before,"after":after,"noop":doc==current.doc,
                    "prerequisites":"Verify DNS, HTTP-01 on port 80, HTTPS on port 443 and external reachability separately."
                });
                self.plans.insert(
                    id,
                    Plan {
                        owner: uid,
                        base: current.id.clone(),
                        doc,
                        expires: Instant::now()
                            + Duration::from_secs(self.settings.plan_seconds.into()),
                    },
                );
                Ok(result)
            }
            Command::Apply { plan } => self.apply(uid, plan),
            Command::Block { host, fingerprint } => {
                let result = self.tls.block(&routing::pattern(&host)?, &fingerprint);
                self.tick();
                result?;
                Ok(json!({"code":"ok","blocked":fingerprint}))
            }
        }
    }
    fn apply(&mut self, uid: u32, id: String) -> Result<Value> {
        for record in &self.store.history {
            if let Some((principal, p)) = &record.receipt
                && p == &id
            {
                if *principal != uid {
                    return Ok(error("forbidden", "different plan owner"));
                }
                return Ok(json!({"code":"ok","plan_id":id,"revision":record.id,"replayed":true}));
            }
        }
        let Some(plan) = self.plans.get(&id) else {
            return Ok(error("unknown_plan", "plan a new review"));
        };
        if plan.owner != uid {
            return Ok(error("forbidden", "different plan owner"));
        }
        if Instant::now() >= plan.expires {
            return Ok(error("expired_plan", "review again"));
        }
        let current = self.store.current();
        if plan.base != current.id {
            return Ok(error("stale_plan", "the head changed, review again"));
        }
        if plan.doc == current.doc {
            return Ok(json!({"code":"ok","plan_id":id,"revision":current.id,"noop":true}));
        }
        let record = Record::next(Some(current), plan.doc.clone(), Some((uid, id.clone())));
        let (view, registry) = self.prepare(&record)?;
        if self.store.commit(record).is_err() {
            return Ok(if self.store.uncertain {
                error("commit_uncertain", "restart and check the receipt")
            } else {
                error("commit_failed", "check state storage and permissions")
            });
        }
        self.live.publish(view);
        self.registry = registry;
        self.plans.remove(&id);
        self.store.prune();
        self.tick();
        Ok(json!({"code":"ok","plan_id":id,"revision":self.store.current().id}))
    }
}
