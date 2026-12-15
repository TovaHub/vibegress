//! A loopback HTTPS issuer with per-test keys and controllable ACME failures.
//! OpenSSL verifies signatures independently of the service's ACME client.

use super::{Server, parse_request, read_head, request};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use openssl::{
    asn1::Asn1Time,
    bn::{BigNum, MsbOption},
    ec::{EcGroup, EcKey},
    ecdsa::EcdsaSig,
    error::ErrorStack,
    hash::MessageDigest,
    nid::Nid,
    pkey::{HasPublic, PKey, Private, Public},
    rand::rand_bytes,
    rsa::Rsa,
    sha::sha256,
    ssl::{SslAcceptor, SslMethod},
    x509::{
        X509, X509Name, X509Ref, X509Req,
        extension::{
            AuthorityKeyIdentifier, BasicConstraints, KeyUsage, SubjectAlternativeName,
            SubjectKeyIdentifier,
        },
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use x509_parser::prelude::{FromDer, GeneralName, ParsedExtension, X509CertificationRequest};

pub struct Ca {
    pub root: PathBuf,
    pub port: u16,
    pub url: String,
    authority: Arc<Authority>,
    server: Server,
}

struct Authority {
    signer: PKey<Private>,
    root: X509,
    state: Mutex<CaState>,
    wake: Condvar,
}

#[derive(Default)]
pub struct CaState {
    pub accounts: Vec<bool>,
    pub attempts: Vec<String>,
    pub orders: BTreeMap<String, Value>,
    pub certs: BTreeMap<String, X509>,
    pub finals: Vec<String>,
    pub endpoints: Vec<u16>,
    pub validations: usize,
    pub ari: usize,
    pub window: i64,
    pub lifetime: i64,
    pub hold: HashSet<String>,
    pub ratelimit: HashSet<String>,
    pub oversize: HashSet<String>,
    pub slow: HashSet<String>,
    pub lose_account: bool,
    pub lose_order: bool,
    jwk: Value,
    released: bool,
    stopped: bool,
}

impl Ca {
    pub fn new(root: &Path) -> Self {
        let signer = ec_key();
        let certificate = sign("Vibegress local test CA", &signer, &signer, None, 3600).unwrap();
        let root = root.join("test-root.pem");
        fs::write(&root, certificate.to_pem().unwrap()).unwrap();
        let authority = Arc::new(Authority {
            signer,
            root: certificate,
            state: Mutex::new(CaState {
                window: 2400,
                lifetime: 3600,
                ..CaState::default()
            }),
            wake: Condvar::new(),
        });
        let issuer = authority.clone();
        let acceptor = issuer.acceptor("localhost");
        let server = Server::new(move |socket| {
            let url = format!("https://localhost:{}", socket.local_addr().unwrap().port());
            // The tests can kill clients mid-exchange or deliberately fail TLS authentication.
            if let Ok(mut stream) = acceptor.accept(socket) {
                let _ = issuer.handle(&url, &mut stream);
                let _ = stream.shutdown();
            }
        });
        Self {
            root,
            port: server.port,
            url: format!("https://localhost:{}", server.port),
            authority,
            server,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, CaState> {
        self.authority.state.lock().unwrap()
    }

    pub fn add_endpoint(&self, port: u16) {
        self.lock().endpoints.push(port);
    }

    pub fn release(&self) {
        self.lock().released = true;
        self.authority.wake.notify_all();
    }

    pub fn stop(&mut self) {
        self.authority
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopped = true;
        self.authority.wake.notify_all();
        self.server.stop();
    }

    pub fn acceptor(&self, host: &str) -> SslAcceptor {
        self.authority.acceptor(host)
    }

    pub fn issue(&self, host: &str) -> (String, String) {
        self.pair(host, ec_key())
    }

    pub fn issue_rsa(&self, host: &str) -> (String, String) {
        self.pair(host, PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap())
    }

    fn pair(&self, host: &str, key: PKey<Private>) -> (String, String) {
        let cert = self.authority.leaf(host, &key);
        (
            String::from_utf8(cert.to_pem().unwrap()).unwrap(),
            String::from_utf8(key.private_key_to_pem_pkcs8().unwrap()).unwrap(),
        )
    }
}

impl Drop for Ca {
    fn drop(&mut self) {
        self.stop();
    }
}

fn curve() -> EcGroup {
    EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap()
}

fn ec_key() -> PKey<Private> {
    PKey::from_ec_key(EcKey::generate(&curve()).unwrap()).unwrap()
}

fn sign<T: HasPublic>(
    name: &str,
    key: &PKey<T>,
    signer: &PKey<Private>,
    issuer: Option<&X509Ref>,
    lifetime: i64,
) -> Result<X509, ErrorStack> {
    let mut subject = X509Name::builder()?;
    subject.append_entry_by_text("CN", name)?;
    let subject = subject.build();
    let mut serial = BigNum::new()?;
    serial.rand(159, MsbOption::ONE, false)?;
    let serial = serial.to_asn1_integer()?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let mut cert = X509::builder()?;
    cert.set_version(2)?;
    cert.set_serial_number(&serial)?;
    cert.set_subject_name(&subject)?;
    cert.set_issuer_name(issuer.map_or(&subject, X509Ref::subject_name))?;
    cert.set_pubkey(key)?;
    cert.set_not_before(Asn1Time::from_unix(now - 2)?.as_ref())?;
    cert.set_not_after(Asn1Time::from_unix(now + lifetime)?.as_ref())?;
    let mut constraints = BasicConstraints::new();
    let mut usage = KeyUsage::new();
    usage.digital_signature();
    if issuer.is_none() {
        constraints.ca();
        usage.key_cert_sign().crl_sign();
    }
    cert.append_extension(constraints.critical().build()?)?;
    cert.append_extension(usage.critical().build()?)?;
    let id = SubjectKeyIdentifier::new().build(&cert.x509v3_context(issuer, None))?;
    cert.append_extension(id)?;
    let authority = AuthorityKeyIdentifier::new()
        .keyid(true)
        .build(&cert.x509v3_context(issuer, None))?;
    cert.append_extension(authority)?;
    if issuer.is_some() {
        let san = SubjectAlternativeName::new()
            .dns(name)
            .build(&cert.x509v3_context(issuer, None))?;
        cert.append_extension(san)?;
    }
    cert.sign(signer, MessageDigest::sha256())?;
    Ok(cert.build())
}

fn decode(value: &Value) -> Vec<u8> {
    B64.decode(value.as_str().unwrap()).unwrap()
}

fn verified_csr(name: &str, csr: &[u8]) -> PKey<Public> {
    let request = X509Req::from_der(csr).unwrap();
    let key = request.public_key().unwrap();
    assert!(request.verify(&key).unwrap(), "invalid CSR signature");
    let (rest, request) = X509CertificationRequest::from_der(csr).unwrap();
    assert!(rest.is_empty());
    let names: Vec<_> = request
        .requested_extensions()
        .unwrap()
        .filter_map(|ext| match ext {
            ParsedExtension::SubjectAlternativeName(san) => Some(san.general_names.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(names, [&[GeneralName::DNSName(name)][..]]);
    key
}

fn verified_payload(jws: &Value, header: &Value, jwk: &Value) -> Value {
    assert_eq!(header["alg"], "ES256");
    assert_eq!(jwk["kty"], "EC");
    assert_eq!(jwk["crv"], "P-256");
    let x = BigNum::from_slice(&decode(&jwk["x"])).unwrap();
    let y = BigNum::from_slice(&decode(&jwk["y"])).unwrap();
    let key = EcKey::from_public_key_affine_coordinates(&curve(), &x, &y).unwrap();
    let signature = decode(&jws["signature"]);
    assert_eq!(signature.len(), 64);
    let (r, s) = signature.split_at(32);
    let signature = EcdsaSig::from_private_components(
        BigNum::from_slice(r).unwrap(),
        BigNum::from_slice(s).unwrap(),
    )
    .unwrap();
    let protected = jws["protected"].as_str().unwrap();
    let payload = jws["payload"].as_str().unwrap();
    let hash = sha256(format!("{protected}.{payload}").as_bytes());
    assert!(
        signature.verify(&hash, &key).unwrap(),
        "invalid ACME signature"
    );
    if payload.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&decode(&jws["payload"])).unwrap()
    }
}

struct Reply {
    status: &'static str,
    extra: String,
    body: Vec<u8>,
}

impl Reply {
    fn bytes(body: Vec<u8>) -> Self {
        Self {
            status: "200 OK",
            extra: String::new(),
            body,
        }
    }

    fn json(value: Value) -> Self {
        Self::bytes(serde_json::to_vec(&value).unwrap())
    }

    fn created(value: Value, location: String) -> Self {
        Self {
            status: "201 Created",
            extra: format!("Location: {location}\r\n"),
            ..Self::json(value)
        }
    }

    fn send(&self, mut stream: impl Write) -> io::Result<()> {
        let mut nonce = [0; 24];
        rand_bytes(&mut nonce)?;
        write!(
            stream,
            "HTTP/1.1 {}\r\n{}Replay-Nonce: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.status,
            self.extra,
            B64.encode(nonce),
            self.body.len()
        )?;
        stream.write_all(&self.body)
    }
}

impl Authority {
    fn leaf<T: HasPublic>(&self, host: &str, key: &PKey<T>) -> X509 {
        let lifetime = self.state.lock().unwrap().lifetime;
        sign(host, key, &self.signer, Some(&self.root), lifetime).unwrap()
    }

    fn acceptor(&self, host: &str) -> SslAcceptor {
        let mut tls = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        let key = ec_key();
        tls.set_private_key(&key).unwrap();
        tls.set_certificate(&self.leaf(host, &key)).unwrap();
        tls.build()
    }

    fn handle(&self, url: &str, stream: &mut (impl Read + Write)) -> io::Result<()> {
        let mut reader = BufReader::new(&mut *stream);
        if reader.fill_buf()?.is_empty() {
            return Ok(());
        }
        let head = read_head(&mut reader);
        let (method, path, fields) = parse_request(&head);
        let reply = match (method, path) {
            ("HEAD", "/nonce") => Reply::bytes(vec![]),
            ("GET", "/directory") => Reply::json(json!({
                "newNonce": format!("{url}/nonce"),
                "newAccount": format!("{url}/account"),
                "newOrder": format!("{url}/order"),
                "revokeCert": format!("{url}/revoke"),
                "renewalInfo": format!("{url}/renew"),
            })),
            ("GET", path) if path.starts_with("/renew/") => {
                let mut state = self.state.lock().unwrap();
                state.ari += 1;
                let start = OffsetDateTime::now_utc() + time::Duration::seconds(state.window);
                let end = start + time::Duration::SECOND;
                Reply {
                    extra: "Retry-After: 120\r\n".into(),
                    ..Reply::json(json!({"suggestedWindow": {
                        "start": start.format(&Rfc3339).unwrap(),
                        "end": end.format(&Rfc3339).unwrap(),
                    }}))
                }
            }
            ("POST", _) => {
                let length = fields
                    .iter()
                    .find(|(k, _)| k == "content-length")
                    .unwrap()
                    .1
                    .parse::<usize>()
                    .unwrap();
                assert!(length < 65536);
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes)?;
                let Some(reply) = self.post(url, path, serde_json::from_slice(&bytes).unwrap())
                else {
                    // Drop the reply after its side effects have become visible.
                    return Ok(());
                };
                reply
            }
            _ => panic!("unexpected issuer request {method} {path}"),
        };
        reply.send(stream)
    }

    fn post(&self, url: &str, path: &str, jws: Value) -> Option<Reply> {
        let header: Value = serde_json::from_slice(&decode(&jws["protected"])).unwrap();
        assert_eq!(header["url"], format!("{url}{path}"));
        let mut state = self.state.lock().unwrap();
        let jwk = header.get("jwk").unwrap_or(&state.jwk).clone();
        let payload = verified_payload(&jws, &header, &jwk);
        if path == "/account" {
            assert!(
                state.jwk.is_null() || state.jwk == jwk,
                "account key changed"
            );
            state.jwk = jwk;
            state
                .accounts
                .push(payload["onlyReturnExisting"].as_bool().unwrap_or(false));
            if std::mem::take(&mut state.lose_account) {
                return None;
            }
            return Some(Reply::created(
                json!({"status":"valid"}),
                format!("{url}/acct/1"),
            ));
        }
        assert_eq!(header["kid"], format!("{url}/acct/1"));
        assert_eq!(jwk, state.jwk);
        if path == "/order" {
            return self.new_order(url, state, payload);
        }

        let (action, id) = path[1..].split_once('/').unwrap();
        let order = &state.orders[id];
        let name = order["identifiers"][0]["value"]
            .as_str()
            .unwrap()
            .to_owned();
        let token = B64.encode(sha256(id.as_bytes()));
        let mut challenge = json!({
            "type":"http-01", "token":token, "status":"pending",
            "url":format!("{url}/challenge/{id}"),
        });
        Some(match action {
            "auth" => Reply::json(json!({
                "identifier":order["identifiers"][0], "status":"pending", "challenges":[challenge]
            })),
            "challenge" => {
                let endpoints = state.endpoints.clone();
                drop(state);
                assert!(!endpoints.is_empty());
                let public =
                    json!({"crv":jwk["crv"], "kty":jwk["kty"], "x":jwk["x"], "y":jwk["y"]});
                let thumb = B64.encode(sha256(&serde_json::to_vec(&public).unwrap()));
                for port in endpoints {
                    let reply =
                        request(port, &name, &format!("/.well-known/acme-challenge/{token}"));
                    assert_eq!(reply.status, 200);
                    assert_eq!(reply.body, format!("{token}.{thumb}").as_bytes());
                }
                let mut state = self.state.lock().unwrap();
                state.validations += 1;
                state.orders.get_mut(id).unwrap()["status"] = json!("ready");
                challenge["status"] = json!("valid");
                Reply::json(challenge)
            }
            "final" => {
                assert_eq!(order["status"], "ready");
                drop(state);
                let key = verified_csr(&name, &decode(&payload["csr"]));
                let cert = self.leaf(&name, &key);
                let mut state = self.state.lock().unwrap();
                assert!(state.certs.insert(id.into(), cert).is_none());
                let order = state.orders.get_mut(id).unwrap();
                order["status"] = json!("valid");
                order["certificate"] = json!(format!("{url}/cert/{id}"));
                state.finals.push(id.into());
                if state.hold.contains(&name) {
                    drop(
                        self.wake
                            .wait_timeout_while(state, Duration::from_secs(30), |s| {
                                !s.released && !s.stopped
                            })
                            .unwrap(),
                    );
                    return None;
                }
                Reply::json(state.orders[id].clone())
            }
            "cert" => Reply::bytes(state.certs[id].to_pem().unwrap()),
            "order" => Reply::json(order.clone()),
            _ => panic!("unexpected issuer endpoint {path}"),
        })
    }

    fn new_order(
        &self,
        url: &str,
        mut state: MutexGuard<'_, CaState>,
        payload: Value,
    ) -> Option<Reply> {
        let name = payload["identifiers"][0]["value"].as_str().unwrap();
        state.attempts.push(name.into());
        if state.ratelimit.contains(name) {
            return Some(Reply {
                status: "429 Too Many Requests",
                extra: "Retry-After: 90\r\n".into(),
                ..Reply::json(json!({
                    "type":"urn:ietf:params:acme:error:rateLimited",
                    "detail":"later","status":429,
                }))
            });
        }
        if state.oversize.contains(name) {
            return Some(Reply::bytes(vec![b' '; 530_000]));
        }
        if state.slow.contains(name) {
            drop(
                self.wake
                    .wait_timeout_while(state, Duration::from_secs(18), |s| !s.stopped)
                    .unwrap(),
            );
            return None;
        }
        let id = (state.orders.len() + 1).to_string();
        let mut order = json!({
            "status":"pending", "identifiers":payload["identifiers"],
            "authorizations":[format!("{url}/auth/{id}")],
            "finalize":format!("{url}/final/{id}"),
        });
        if let Some(replaces) = payload.get("replaces") {
            order["replaces"] = replaces.clone();
        }
        state.orders.insert(id.clone(), order.clone());
        if std::mem::take(&mut state.lose_order) {
            return None;
        }
        Some(Reply::created(order, format!("{url}/order/{id}")))
    }
}
