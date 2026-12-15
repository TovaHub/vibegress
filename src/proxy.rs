mod headers;
mod pipe;
mod upgrade;
use crate::{
    config::{CookieSource, ErrorPage, Ingress, UpstreamMethod},
    live::Route,
    telemetry::Outcome,
    upstream::{self, BoxError, Lease, Payload},
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, StatusCode, Version, body::Body, header::HeaderValue};
use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock, atomic::AtomicU64},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Clone)]
pub struct Sessions {
    pub upgrades: Arc<Semaphore>,
    pub tasks: TaskTracker,
    pub stop: CancellationToken,
}

pub struct Exchange<'a> {
    pub outcome: Outcome,
    pub permit: OwnedSemaphorePermit,
    pub route: Route,
    pub authority: HeaderValue,
    pub peer: SocketAddr,
    pub secure: bool,
    pub upgrade_sent: &'a OnceLock<Arc<AtomicU64>>,
}

pub fn reply(status: StatusCode, body: impl Into<Bytes>, mut log: Outcome) -> Response<Payload> {
    log.status = status.as_u16();
    log.reason = "complete";
    let data = body.into();
    log.bytes = data.len() as u64;
    let mut response = Response::new(Full::new(data).map_err(|x| match x {}).boxed_unsync());
    *response.status_mut() = status;
    response
}

struct Transfer {
    log: Outcome,
    lease: Lease,
    _request: OwnedSemaphorePermit,
}

fn selected_method<'a>(rule: &'a UpstreamMethod, uri: &hyper::Uri) -> Option<&'a hyper::Method> {
    match rule {
        UpstreamMethod::Fixed(method) => Some(method),
        UpstreamMethod::Query { key, allowed } => {
            let mut values = uri.query()?.split('&').filter_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (name == key).then_some(value)
            });
            let selected = values.next()?;
            if values.next().is_some() {
                return None;
            }
            allowed.iter().find(|method| method.as_str() == selected)
        }
    }
}

pub async fn execute(
    mut req: Request<Payload>,
    exchange: Exchange<'_>,
    sessions: Sessions,
    ingress: &Ingress,
) -> Response<Payload> {
    let Exchange {
        mut outcome,
        permit,
        route:
            Route {
                group,
                chunked_response,
                error_page,
                upstream_method,
                upgrade_protocol,
                cookie_fields,
                request_fields,
                ..
            },
        authority,
        peer,
        secure,
        upgrade_sent,
    } = exchange;
    let trailers = match req.version() {
        Version::HTTP_11 => headers::contains(req.headers(), "te", "trailers"),
        Version::HTTP_2 | Version::HTTP_3 => true,
        _ => false,
    };
    let http11 = req.version() == Version::HTTP_11;
    let requested = if http11 && req.method() == hyper::Method::GET {
        headers::upgrade(req.headers(), upgrade_protocol.as_ref())
    } else {
        None
    };
    let mut rewritten = false;
    if requested.is_none()
        && req.method() != hyper::Method::HEAD
        && let Some(rule) = upstream_method
    {
        let Some(method) = selected_method(&rule, req.uri()) else {
            return reply(StatusCode::BAD_REQUEST, "", outcome);
        };
        rewritten = req.method() != method;
        *req.method_mut() = method.clone();
    }
    let page = error_page
        .filter(|page| {
            requested.is_none() && !rewritten && matches!(*req.method(), hyper::Method::GET | hyper::Method::HEAD)
                && !matches!(page.as_ref(), ErrorPage::Fetch { path, .. } if path == req.uri().path())
        })
        .map(|page| (page, req.method().clone(), authority.clone()));
    let upgrade = if requested.is_some() {
        let Ok(slot) = sessions.upgrades.clone().try_acquire_owned() else {
            return reply(StatusCode::SERVICE_UNAVAILABLE, "", outcome);
        };
        Some((hyper::upgrade::on(&mut req), slot))
    } else {
        None
    };
    let request_trailers = req.version() != Version::HTTP_10;
    let allowed = headers::clean(req.headers_mut(), request_trailers, requested.clone());
    headers::join_cookies(req.headers_mut());
    headers::forward(req.headers_mut(), peer.ip(), authority, secure, ingress);
    headers::request_fields(req.headers_mut(), &request_fields, peer);
    headers::cookie_fields(req.headers_mut(), &cookie_fields, CookieSource::Request);
    // Hyper assumes GET and HEAD have no body when the length is unknown.
    // Choose framing on this hop after removing the client's hop fields.
    if matches!(*req.method(), hyper::Method::GET | hyper::Method::HEAD)
        && !req.body().is_end_stream()
        && req.body().size_hint().exact().is_none()
        && !req.headers().contains_key("content-length")
    {
        req.headers_mut()
            .insert("transfer-encoding", HeaderValue::from_static("chunked"));
    }
    if trailers && requested.is_none() {
        req.headers_mut()
            .insert("te", HeaderValue::from_static("trailers"));
        req.headers_mut()
            .insert("connection", HeaderValue::from_static("TE"));
    }
    let (mut resp, mut lease) = match pipe::send(
        req,
        &group,
        allowed,
        outcome.uploaded.clone(),
        requested.is_none() && !rewritten,
    )
    .await
    {
        Ok(result) => result,
        Err(e) => return reply(e.status(), "", outcome),
    };
    if let Some((page, method, host)) = page {
        let code = resp.status().as_u16();
        match page.as_ref() {
            ErrorPage::Text { statuses, body } if statuses.contains(&code) => {
                pipe::discard(resp.body_mut()).await;
                lease.finish(true);
                let mut response = reply(resp.status(), body.clone(), outcome);
                headers::error_text(resp.headers_mut(), response.headers_mut());
                return response;
            }
            ErrorPage::Fetch { status, path } if *status == code => {
                // Retire the original exchange before acquiring another permit. The
                // page is a distinct bodyless request with no client credentials.
                pipe::discard(resp.body_mut()).await;
                lease.finish(true);
                drop((resp, lease));
                let mut page_req = Request::builder()
                    .method(method)
                    .uri(path.as_str())
                    .header("host", host)
                    .body(upstream::empty())
                    .expect("compiled error page");
                // Resolve mappings from this clean request and the same socket.
                headers::request_fields(page_req.headers_mut(), &request_fields, peer);
                (resp, lease) = match group.send(page_req, false, group.deadline(true).0).await {
                    Ok(result) => result,
                    Err(e) => return reply(e.status(), "", outcome),
                };
            }
            _ => {}
        }
    }
    let switching = resp.status() == StatusCode::SWITCHING_PROTOCOLS;
    let offered = if http11 {
        headers::upgrade(resp.headers(), upgrade_protocol.as_ref())
    } else {
        None
    };
    if switching && (requested.is_none() || offered != requested) {
        lease.finish(false);
        return reply(StatusCode::BAD_GATEWAY, "", outcome);
    }
    // An HTTP/1 offer does not switch protocols until both sides agree on 101.
    let allowed = headers::response(resp.headers_mut(), trailers, offered);
    if chunked_response && http11 && !switching && !resp.body().is_end_stream() {
        // The origin decoder still enforces its length. Hyper frames this hop
        // and only writes the last chunk on successful completion.
        resp.headers_mut().remove("content-length");
        resp.headers_mut()
            .insert("transfer-encoding", HeaderValue::from_static("chunked"));
    }
    headers::cookie_fields(resp.headers_mut(), &cookie_fields, CookieSource::Response);
    outcome.status = resp.status().as_u16();
    if switching && let Some((client, slot)) = upgrade {
        outcome.upgrade_sent = Some(upgrade_sent.get_or_init(Arc::default).clone());
        let origin = hyper::upgrade::on(&mut resp);
        upgrade::register(
            sessions,
            slot,
            Transfer {
                log: outcome,
                lease,
                _request: permit,
            },
            client,
            origin,
        );
        return resp.map(|b| b.map_err(Into::into).boxed_unsync());
    }
    let transfer = Transfer {
        log: outcome,
        lease,
        _request: permit,
    };
    resp.map(|b| pipe::download(b, allowed, transfer, group.response_idle()))
}
