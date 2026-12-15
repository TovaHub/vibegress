use super::State;
use crate::{
    config::{Https, MethodPolicy},
    proxy::{self, Exchange, reply},
    routing,
    upstream::Payload,
};
use hyper::{Request, Response, StatusCode as Code, Version, header::HeaderValue};
use std::{
    io,
    net::SocketAddr,
    sync::{Arc, OnceLock, atomic::Ordering::Relaxed},
};

type Identity = (String, String);
pub struct Connection {
    pub state: Arc<State>,
    peer: SocketAddr,
    pub secure: bool,
    pub identity: OnceLock<Identity>,
    pub(super) upgrade_sent: OnceLock<Arc<std::sync::atomic::AtomicU64>>,
}

// Reject ambiguous credentials and conditions before selecting a site. The
// transport decoder owns framing and may already have combined equal lengths.
fn repeated_singleton(headers: &hyper::HeaderMap) -> bool {
    headers.len() != headers.keys_len()
        && [
            "host",
            "authorization",
            "proxy-authorization",
            "expect",
            "content-range",
            "content-length",
            "if-range",
            "if-modified-since",
            "if-unmodified-since",
            "if-match",
            "if-none-match",
        ]
        .iter()
        .any(|name| headers.get_all(*name).iter().nth(1).is_some())
}

fn authority(req: &Request<Payload>) -> Option<(String, HeaderValue)> {
    let raw = req.headers().get("host");
    let uri = req.uri().authority();
    let value = match (raw, uri) {
        (Some(host), _) => host.clone(),
        (None, Some(a)) if matches!(req.version(), Version::HTTP_2 | Version::HTTP_3) => {
            HeaderValue::try_from(a.as_str()).ok()?
        }
        _ => return None,
    };
    let parsed = routing::authority(value.to_str().ok()?).ok()?;
    if let Some(a) = uri
        && routing::authority(a.as_str()).ok()? != parsed
    {
        return None;
    }
    Some((parsed.0, value))
}
impl Connection {
    pub(super) fn new(state: Arc<State>, peer: SocketAddr, secure: bool) -> Self {
        Self {
            state,
            peer: SocketAddr::new(peer.ip().to_canonical(), peer.port()),
            secure,
            identity: OnceLock::new(),
            upgrade_sent: OnceLock::new(),
        }
    }

    pub async fn handle(
        self: Arc<Self>,
        mut req: Request<Payload>,
    ) -> io::Result<Response<Payload>> {
        let state = &self.state;
        let view = state.live.read();
        let mut outcome = state.metrics.begin(view.revision.clone());
        outcome.client_stop = req.extensions().get().cloned();
        let Ok(permit) = state.requests.clone().try_acquire_owned() else {
            state.metrics.saturated.fetch_add(1, Relaxed);
            return Ok(reply(Code::SERVICE_UNAVAILABLE, "", outcome));
        };
        let supported = match req.version() {
            Version::HTTP_10 => state.settings.http10,
            Version::HTTP_11 | Version::HTTP_2 | Version::HTTP_3 => true,
            _ => false,
        };
        if !supported
            || !routing::valid_path(req.uri().path())
            || req.method() == hyper::Method::CONNECT
            || repeated_singleton(req.headers())
        {
            return Ok(reply(Code::BAD_REQUEST, "", outcome));
        }
        let Some((name, authority)) = authority(&req) else {
            return Ok(reply(Code::BAD_REQUEST, "", outcome));
        };
        let site = routing::site(&view.sites, &name);
        if let Some((bound, id)) = self.identity.get()
            && (bound != &name || site.is_none_or(|s| &s.identity != id))
        {
            let mut resp = reply(Code::MISDIRECTED_REQUEST, "", outcome);
            if matches!(req.version(), Version::HTTP_10 | Version::HTTP_11) {
                resp.headers_mut()
                    .insert("connection", HeaderValue::from_static("close"));
            }
            return Ok(resp);
        }
        let Some(site) = site else {
            return Ok(reply(Code::NOT_FOUND, "", outcome));
        };
        self.identity
            .get_or_init(|| (name.clone(), site.identity.clone()));
        if site.method_policy == MethodPolicy::UppercaseOrClose
            && !req
                .method()
                .as_str()
                .bytes()
                .all(|c| c.is_ascii_uppercase() || matches!(c, b'_' | b'-'))
        {
            // A service error closes HTTP/1 or resets just this HTTP/2 stream.
            outcome.reason = "method_rejected";
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = req.uri().path();
        if let Some(token) = path.strip_prefix("/.well-known/acme-challenge/") {
            if !self.secure
                && req.method() == hyper::Method::GET
                && req.uri().query().is_none()
                && let Some(answer) = site
                    .challenge
                    .as_ref()
                    .and_then(|entry| entry.response(token))
            {
                return Ok(reply(Code::OK, answer, outcome));
            }
            return Ok(reply(Code::NOT_FOUND, "", outcome));
        }
        let settings = &state.settings;
        if !self.secure {
            match site.mode {
                Https::Local => {}
                Https::Front if settings.ingress.trusts(self.peer.ip()) => {}
                Https::Front => return Ok(reply(Code::FORBIDDEN, "", outcome)),
                Https::Auto | Https::Provided => {
                    if !site.certificate.as_ref().is_some_and(|c| c.valid()) {
                        return Ok(reply(Code::SERVICE_UNAVAILABLE, "", outcome));
                    }
                    let port = settings.https.unwrap().port();
                    let suffix = if port == 443 {
                        String::new()
                    } else {
                        format!(":{port}")
                    };
                    let Some(pq) = req.uri().path_and_query() else {
                        return Ok(reply(Code::BAD_REQUEST, "", outcome));
                    };
                    let mut response = reply(Code::PERMANENT_REDIRECT, "", outcome);
                    if let Ok(url) = HeaderValue::try_from(format!("https://{name}{suffix}{pq}")) {
                        response.headers_mut().insert("location", url);
                    } else {
                        *response.status_mut() = Code::BAD_REQUEST;
                    }
                    return Ok(response);
                }
            }
        }
        let Some((prefix, route)) = routing::route(&site.routes, path) else {
            return Ok(reply(Code::NOT_FOUND, "", outcome));
        };
        if route.strip_prefix {
            let Some(target) = routing::without_prefix(req.uri(), prefix) else {
                return Ok(reply(Code::BAD_REQUEST, "", outcome));
            };
            *req.uri_mut() = target;
        }
        outcome.route = Some(route.label.clone());
        let exchange = Exchange {
            outcome,
            permit,
            route: route.clone(),
            authority,
            peer: self.peer,
            secure: self.secure,
            upgrade_sent: &self.upgrade_sent,
        };
        drop(view);
        Ok(proxy::execute(req, exchange, state.sessions.clone(), &settings.ingress).await)
    }
}
