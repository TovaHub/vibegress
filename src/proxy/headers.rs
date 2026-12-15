use crate::config::{CookieField, CookieSource, Ingress, RequestField, RequestInput};
use hyper::{
    HeaderMap,
    header::{CONNECTION, COOKIE, EXPIRES, HeaderName, HeaderValue, SET_COOKIE, TRAILER},
};
use std::net::{IpAddr, SocketAddr};

fn tokens<'a>(headers: &'a HeaderMap, name: &str) -> impl Iterator<Item = &'a str> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
}
pub fn contains(headers: &HeaderMap, name: &str, value: &str) -> bool {
    tokens(headers, name).any(|v| v.eq_ignore_ascii_case(value))
}

pub fn upgrade(headers: &HeaderMap, extra: Option<&HeaderValue>) -> Option<HeaderValue> {
    let mut values = headers.get_all("upgrade").iter();
    let token = values.next()?.as_bytes();
    if values.next().is_some() || !contains(headers, "connection", "upgrade") {
        return None;
    }
    if token.eq_ignore_ascii_case(b"websocket") {
        return Some(HeaderValue::from_static("websocket"));
    }
    extra
        .filter(|value| token.eq_ignore_ascii_case(value.as_bytes()))
        .cloned()
}

// Deliver one ordered Cookie field to the origin, including when HTTP/2
// or HTTP/3 split it for compression. Embedded commas are data.
pub fn join_cookies(headers: &mut HeaderMap) {
    if headers.get_all(COOKIE).iter().nth(1).is_some() {
        let mut value = combine(headers, &COOKIE, b"; ").expect("multiple Cookie values");
        value.set_sensitive(true);
        headers.insert(COOKIE, value);
    }
}

fn combine(headers: &HeaderMap, name: &HeaderName, separator: &[u8]) -> Option<HeaderValue> {
    let mut lines = headers.get_all(name).iter();
    let first = lines.next()?;
    let Some(second) = lines.next() else {
        return Some(first.clone());
    };
    let mut joined = first.as_bytes().to_vec();
    for field in std::iter::once(second).chain(lines) {
        joined.extend_from_slice(separator);
        joined.extend_from_slice(field.as_bytes());
    }
    Some(
        HeaderValue::from_maybe_shared(bytes::Bytes::from(joined))
            .expect("valid field values joined with a visible separator"),
    )
}

pub fn request_fields(headers: &mut HeaderMap, rules: &[RequestField], peer: SocketAddr) {
    for rule in rules {
        // Always remove an incoming destination, including on a missing input.
        headers.remove(&rule.field);
        let mut value = match &rule.input {
            RequestInput::PeerIp => HeaderValue::try_from(peer.ip().to_string()).unwrap(),
            RequestInput::PeerPort => HeaderValue::from(peer.port()),
            RequestInput::Header(name) => {
                let Some(value) = combine(headers, name, b", ") else {
                    continue;
                };
                value
            }
        };
        value.set_sensitive(true);
        headers.insert(rule.field.clone(), value);
    }
}

pub fn cookie_fields(headers: &mut HeaderMap, rules: &[CookieField], source: CookieSource) {
    for rule in rules.iter().filter(|rule| rule.source == source) {
        // A missing cookie must not leave an injected destination in place.
        headers.remove(&rule.field);
        let input = match source {
            CookieSource::Request => COOKIE,
            CookieSource::Response => SET_COOKIE,
        };
        for line in headers
            .get_all(input)
            .iter()
            .filter_map(|v| v.to_str().ok())
        {
            let mut parts = line.split(';');
            let pairs = parts.by_ref().take(match source {
                CookieSource::Request => usize::MAX,
                CookieSource::Response => 1,
            });
            let Some((_, value)) = pairs
                .filter_map(|pair| pair.trim().split_once('='))
                .find(|(name, _)| name.trim_end_matches(' ') == rule.name)
            else {
                continue;
            };
            let value = value.trim_start_matches(' ');
            if value.is_empty() {
                break;
            }
            // Never project a protected response cookie into a script-visible header.
            if source == CookieSource::Response
                && parts.any(|attr| {
                    let key = attr.split('=').next().unwrap_or_default().trim();
                    key.eq_ignore_ascii_case("httponly") || key.eq_ignore_ascii_case("secure")
                })
            {
                break;
            }
            if let Ok(mut field) = HeaderValue::try_from(value) {
                field.set_sensitive(true);
                headers.insert(rule.field.clone(), field);
            }
            break;
        }
    }
}

pub fn response(
    headers: &mut HeaderMap,
    trailers: bool,
    upgrade: Option<HeaderValue>,
) -> Vec<HeaderName> {
    let allowed = clean(headers, trailers, upgrade);
    if headers.get_all(EXPIRES).iter().nth(1).is_some() {
        headers.insert(EXPIRES, headers[EXPIRES].clone());
    }
    allowed
}

pub fn clean(
    headers: &mut HeaderMap,
    trailers: bool,
    upgrade: Option<HeaderValue>,
) -> Vec<HeaderName> {
    let options: Vec<_> = tokens(headers, "connection")
        .filter_map(|n| HeaderName::try_from(n).ok())
        .collect();
    for name in &options {
        headers.remove(name);
    }
    let allowed = tokens(headers, "trailer")
        .filter_map(|n| HeaderName::try_from(n).ok())
        .filter(|n| {
            trailers
                && !options.contains(n)
                && !matches!(
                    n.as_str(),
                    "authorization"
                        | "host"
                        | "cookie"
                        | "set-cookie"
                        | "content-length"
                        | "content-type"
                        | "content-encoding"
                        | "transfer-encoding"
                        | "te"
                        | "trailer"
                        | "connection"
                        | "upgrade"
                        | "proxy-authorization"
                        | "proxy-authenticate"
                        | "keep-alive"
                )
        })
        .collect::<Vec<_>>();
    for field in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "transfer-encoding",
        "te",
        "trailer",
        "upgrade",
    ] {
        headers.remove(field);
    }
    if !allowed.is_empty() {
        let names = allowed
            .iter()
            .map(HeaderName::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        headers.insert(TRAILER, HeaderValue::try_from(names).unwrap());
    }
    if let Some(protocol) = upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert("upgrade", protocol);
    }
    allowed
}

pub fn error_text(origin: &mut HeaderMap, response: &mut HeaderMap) {
    clean(origin, false, None);
    for name in ["www-authenticate", "allow", "retry-after", "content-range"] {
        for value in origin.get_all(name) {
            response.append(name, value.clone());
        }
    }
    response.insert(
        "content-type",
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response.insert("cache-control", HeaderValue::from_static("no-store"));
}

fn forwarded_ip(value: &str) -> Option<IpAddr> {
    if let Some(literal) = value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return literal.parse().ok().map(IpAddr::V6);
    }
    value
        .parse()
        .ok()
        .or_else(|| value.parse::<SocketAddr>().ok().map(|addr| addr.ip()))
}

pub fn forward(
    h: &mut HeaderMap,
    peer: IpAddr,
    authority: HeaderValue,
    secure: bool,
    ingress: &Ingress,
) {
    let mut client = peer;
    let mut https = secure;
    let source = ingress.client_ip_header.as_str();
    if ingress.trusts(peer) {
        https |= h
            .get_all("x-forwarded-proto")
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"));
        // A malformed nearest field is a boundary. Skipping it would let an
        // earlier sender supply the address on behalf of an unknown hop.
        'chain: for line in h.get_all(source).iter().rev() {
            let Ok(value) = line.to_str() else { break };
            for hop in value.rsplit(',') {
                let Some(ip) = forwarded_ip(hop.trim()) else {
                    break 'chain;
                };
                client = ip.to_canonical();
                if ingress.single_hop || !ingress.trusts(client) {
                    break 'chain;
                }
            }
        }
    }
    h.remove(source);
    for field in [
        "forwarded",
        "x-real-ip",
        "x-forwarded-port",
        "x-forwarded-server",
        "x-forwarded-ssl",
        "x-forwarded-prefix",
    ] {
        h.remove(field);
    }
    h.insert("host", authority.clone());
    h.insert("x-forwarded-host", authority);
    h.insert(
        "x-forwarded-for",
        HeaderValue::try_from(client.to_string()).unwrap(),
    );
    h.insert(
        "x-forwarded-proto",
        HeaderValue::from_static(if https { "https" } else { "http" }),
    );
}
