use crate::routing;
use anyhow::{Context, Result, bail, ensure};
use hyper::header::HeaderName;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};

// These ceilings are part of the process settings, never a hot edit.
pub const REQUESTS: usize = 256;
pub const ATTEMPTS: usize = 256;
pub const PER_ORIGIN: usize = 64;
pub const IDLE_POOLS: usize = 192;
pub const HANDSHAKES: usize = 32;
pub const UPGRADES: usize = 64;
pub const H2_STREAMS: u32 = 32;
pub const ADMIN: usize = 16;
pub const PLANS: usize = 64;
pub const HEADERS: usize = 32768;

#[derive(Clone, clap::Args, Serialize)]
pub struct Settings {
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub http: SocketAddr,
    #[arg(long)]
    pub https: Option<SocketAddr>,
    /// Accept HTTP/1.0 requests with an explicit Host field.
    #[arg(long)]
    pub http10: bool,
    /// Serve HTTP/3 on UDP at the HTTPS address.
    #[arg(long, requires = "https")]
    pub http3: bool,
    #[arg(long, default_value = "127.0.0.0/8,::1/128", value_delimiter = ',')]
    pub allow: Vec<IpNet>,
    #[command(flatten)]
    #[serde(flatten)]
    pub ingress: Ingress,
    #[arg(long)]
    pub dns: Option<SocketAddr>,
    #[arg(long)]
    pub ca: Option<PathBuf>,
    #[arg(long)]
    pub directory: Option<String>,
    #[arg(long)]
    pub accept_terms: bool,
    #[arg(long, default_value = "single")]
    pub role: Role,
    #[arg(long)]
    pub deployment: Option<String>,
    #[arg(long)]
    pub endpoint: Vec<SocketAddr>,
    #[arg(long,default_value="256",value_parser=clap::value_parser!(u16).range(4..=4096))]
    pub connections: u16,
    /// Consecutive upstream failures before cooldown. Zero keeps trying the target.
    #[arg(long, default_value_t = 3)]
    pub max_fails: u32,
    #[arg(long,default_value="10",value_parser=clap::value_parser!(u16).range(1..=300))]
    pub drain_seconds: u16,
    #[arg(long,default_value="300",value_parser=clap::value_parser!(u16).range(1..=3600))]
    pub plan_seconds: u16,
}

#[derive(Clone, clap::Args, Serialize)]
pub struct Ingress {
    /// Accept client identity only from peers in these networks.
    #[arg(long)]
    pub trust: Vec<IpNet>,
    /// Address field written by the trusted ingress.
    #[arg(long, requires = "trust", default_value = "x-forwarded-for", value_parser = address_field)]
    pub client_ip_header: String,
    /// Read only the rightmost address, even when it is a trusted proxy.
    #[arg(long, requires = "trust")]
    pub single_hop: bool,
}

impl Ingress {
    pub fn trusts(&self, peer: IpAddr) -> bool {
        self.trust.iter().any(|net| net.contains(&peer))
    }
}

fn custom_field(key: &str) -> bool {
    key.starts_with("x-")
        && key.len() > 2
        && !key.starts_with("x-forwarded-")
        && !key.starts_with("x-accel-")
}

fn address_field(value: &str) -> Result<String> {
    let name = HeaderName::from_bytes(value.as_bytes())?;
    let key = name.as_str();
    ensure!(
        key == "x-forwarded-for" || custom_field(key),
        "use X-Forwarded-For or a dedicated X- address field"
    );
    Ok(key.to_owned())
}

#[derive(Clone, Copy, clap::ValueEnum, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Single,
    Issuer,
    Follower,
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.http.port() != 0 && self.https.is_none_or(|a| a.port() != 0 && a != self.http),
            "invalid listeners"
        );
        if let Some(url) = &self.directory {
            let uri: hyper::Uri = url.parse()?;
            ensure!(
                uri.scheme_str() == Some("https")
                    && uri.host().is_some()
                    && !url.contains(['@', '?', '#']),
                "issuer directory requires HTTPS"
            );
        }
        ensure!(
            self.endpoint.len() <= 2
                && self
                    .endpoint
                    .iter()
                    .all(|a| a.port() != 0 && !a.ip().is_unspecified()),
            "invalid challenge endpoints"
        );
        if self.role != Role::Single {
            ensure!(
                self.deployment.as_ref().is_some_and(|d| !d.is_empty()) && self.directory.is_some(),
                "set a shared deployment ID and epoch, and issuer directory"
            );
            ensure!(
                self.role == Role::Follower
                    || (self.endpoint.len() == 2 && self.endpoint[0] != self.endpoint[1]),
                "issuer requires two direct HTTP endpoints"
            );
        }
        Ok(())
    }
    pub fn permits(&self, addr: SocketAddr) -> bool {
        let ip = addr.ip().to_canonical();
        self.allow.iter().any(|net| net.contains(&ip))
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && ![Some(self.http), self.https]
                .into_iter()
                .flatten()
                .any(|a| {
                    a.port() == addr.port()
                        && (a.ip().is_unspecified() || a.ip().to_canonical() == ip)
                })
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Https {
    Auto,
    Provided,
    Front,
    Local,
}
#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum MethodPolicy {
    #[default]
    Token,
    UppercaseOrClose,
}
impl MethodPolicy {
    fn is_default(&self) -> bool {
        *self == Self::Token
    }
}
#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    #[default]
    Off,
    ConnectOnce,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub schema_version: u32,
    pub sites: Vec<Site>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub host: String,
    pub https: Https,
    #[serde(default, skip_serializing_if = "MethodPolicy::is_default")]
    pub method_policy: MethodPolicy,
    pub routes: Vec<Route>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub prefix: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strip_prefix: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chunked_response: bool,
    pub upstreams: Vec<String>,
    #[serde(default = "connect_default")]
    pub connect_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_timeout_ms: Option<u64>,
    #[serde(default)]
    pub retry: Retry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_page: Option<ErrorPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_method: Option<UpstreamMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cookie_fields: Vec<CookieField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_fields: Vec<RequestField>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub struct RequestField {
    pub input: RequestInput,
    pub field: HeaderName,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestInput {
    PeerIp,
    PeerPort,
    Header(HeaderName),
}

fn destination(value: &str) -> Result<HeaderName> {
    let name = HeaderName::from_bytes(value.as_bytes())?;
    ensure!(
        custom_field(name.as_str()) && name != "x-real-ip",
        "destination must be a custom X- field outside forwarding controls"
    );
    Ok(name)
}

impl TryFrom<String> for RequestField {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        let (source, dest) = value.split_once('=').context("missing request field")?;
        let input = match source {
            "peer-ip" => RequestInput::PeerIp,
            "peer-port" => RequestInput::PeerPort,
            _ => {
                let name = source
                    .strip_prefix("header:")
                    .context("expected peer-ip, peer-port or header:NAME")?;
                let name = HeaderName::from_bytes(name.as_bytes())?;
                ensure!(
                    !matches!(
                        name.as_str(),
                        "cookie" | "authorization" | "proxy-authorization"
                    ),
                    "cannot copy credential fields"
                );
                RequestInput::Header(name)
            }
        };
        Ok(Self {
            input,
            field: destination(dest)?,
        })
    }
}

impl From<RequestField> for String {
    fn from(rule: RequestField) -> Self {
        let source = match rule.input {
            RequestInput::PeerIp => "peer-ip".into(),
            RequestInput::PeerPort => "peer-port".into(),
            RequestInput::Header(name) => format!("header:{name}"),
        };
        format!("{source}={}", rule.field)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieSource {
    Request,
    Response,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub struct CookieField {
    pub source: CookieSource,
    pub name: String,
    pub field: HeaderName,
}

impl TryFrom<String> for CookieField {
    type Error = anyhow::Error;

    fn try_from(input: String) -> Result<Self> {
        let (source, pair) = input.split_once(':').context("missing cookie source")?;
        let source = match source {
            "request" => CookieSource::Request,
            "response" => CookieSource::Response,
            _ => bail!("cookie source must be request or response"),
        };
        let (name, field) = pair.split_once('=').context("missing cookie field")?;
        // Cookie names are case-sensitive tokens. Only normalize the destination.
        HeaderName::from_bytes(name.as_bytes()).context("invalid cookie name")?;
        let field = destination(field)?;
        Ok(Self {
            source,
            name: name.into(),
            field,
        })
    }
}

impl From<CookieField> for String {
    fn from(rule: CookieField) -> Self {
        let source = match rule.source {
            CookieSource::Request => "request",
            CookieSource::Response => "response",
        };
        format!("{source}:{}={}", rule.name, rule.field)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub enum UpstreamMethod {
    Fixed(hyper::Method),
    Query {
        key: String,
        allowed: Vec<hyper::Method>,
    },
}

impl TryFrom<String> for UpstreamMethod {
    type Error = anyhow::Error;

    fn try_from(input: String) -> Result<Self> {
        fn parse(name: &str) -> Result<hyper::Method> {
            ensure!(
                matches!(
                    name,
                    "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
                ),
                "unsupported upstream method"
            );
            Ok(name.parse()?)
        }
        let Some((key, values)) = input.split_once('=') else {
            return Ok(Self::Fixed(parse(&input)?));
        };
        ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid method query key"
        );
        let mut allowed = Vec::new();
        for name in values.split(',') {
            let method = parse(name)?;
            ensure!(!allowed.contains(&method), "duplicate upstream method");
            allowed.push(method);
        }
        Ok(Self::Query {
            key: key.into(),
            allowed,
        })
    }
}

impl From<UpstreamMethod> for String {
    fn from(value: UpstreamMethod) -> Self {
        match value {
            UpstreamMethod::Fixed(method) => method.to_string(),
            UpstreamMethod::Query { key, allowed } => {
                let names: Vec<_> = allowed.iter().map(hyper::Method::as_str).collect();
                format!("{key}={}", names.join(","))
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ErrorPage {
    Fetch { status: u16, path: String },
    Text { statuses: Vec<u16>, body: String },
}

impl ErrorPage {
    fn parse(input: &str) -> Result<Self> {
        let (codes, target) = input
            .split_once('=')
            .context("expected STATUS=TARGET or off")?;
        Ok(if let Some(body) = target.strip_prefix("text:") {
            Self::Text {
                statuses: codes
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .context("invalid error page statuses")?,
                body: body.into(),
            }
        } else {
            Self::Fetch {
                status: codes.parse().context("invalid error page status")?,
                path: target.into(),
            }
        })
    }

    fn validate(&mut self) -> Result<()> {
        match self {
            Self::Fetch { status, path } => {
                ensure!(
                    (500..=599).contains(status)
                        && routing::valid_path(path)
                        && !path.starts_with("//")
                        && !path.contains(['?', '#', '\\'])
                        && path.parse::<hyper::Uri>().is_ok(),
                    "expected a 5xx status and an absolute path without a query"
                );
            }
            Self::Text { statuses, .. } => {
                statuses.sort_unstable();
                ensure!(
                    !statuses.is_empty()
                        && statuses.iter().all(|s| (400..=599).contains(s))
                        && statuses.windows(2).all(|pair| pair[0] != pair[1]),
                    "expected distinct 4xx or 5xx statuses"
                );
            }
        }
        Ok(())
    }
}
fn connect_default() -> u64 {
    3000
}

#[derive(Clone, Serialize, Deserialize, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    #[arg(long)]
    pub host: String,
    #[arg(long)]
    pub prefix: Option<String>,
    /// Remove the matched non-root prefix from the path sent to the origin.
    #[arg(long)]
    pub strip_prefix: Option<bool>,
    /// Send nonempty HTTP/1.1 origin responses using chunked transfer coding.
    #[arg(long)]
    pub chunked_response: Option<bool>,
    #[arg(long)]
    pub https: Option<Https>,
    /// Restrict method spelling for the whole site or preserve HTTP tokens
    #[arg(long)]
    pub method_policy: Option<MethodPolicy>,
    #[arg(long)]
    pub upstream: Vec<String>,
    #[arg(long)]
    pub connect_timeout_ms: Option<u64>,
    /// Origin response header and body idle timeout. Zero restores defaults.
    #[arg(long)]
    pub read_timeout_ms: Option<u64>,
    #[arg(long)]
    pub retry: Option<Retry>,
    /// Fetch a page for an origin 5xx or replace error content with plain text
    #[arg(long, value_name = "STATUS=PATH|CODES=text:BODY|off")]
    pub error_page: Option<String>,
    /// Set an origin method or select from an explicit list by query key
    #[arg(long, value_name = "METHOD|KEY=METHOD,...|off")]
    pub upstream_method: Option<String>,
    /// Allow one additional HTTP/1.1 upgrade protocol on this route.
    #[arg(long, value_name = "NAME[/VERSION]|off")]
    pub upgrade_protocol: Option<String>,
    /// Replace cookie projections for this route. Use only non-sensitive values.
    #[arg(long, value_name = "request:NAME=X-FIELD|response:NAME=X-FIELD|off")]
    #[serde(default)]
    pub cookie_field: Vec<String>,
    /// Copy socket peer metadata or a request header into a custom origin field.
    #[arg(
        long,
        value_name = "peer-ip=X-FIELD|peer-port=X-FIELD|header:NAME=X-FIELD|off"
    )]
    #[serde(default)]
    pub request_field: Vec<String>,
    #[arg(long)]
    pub delete: bool,
}

fn replace_fields<T: TryFrom<String, Error = anyhow::Error>>(
    fields: &mut Vec<T>,
    edit: Vec<String>,
) -> Result<()> {
    if edit == ["off"] {
        fields.clear();
    } else if !edit.is_empty() {
        *fields = edit.into_iter().map(T::try_from).collect::<Result<_>>()?;
    }
    Ok(())
}

impl Document {
    pub fn edit(&mut self, edit: Edit) -> Result<()> {
        let host = routing::pattern(&edit.host)?;
        let idx = self.sites.iter().position(|s| s.host == host);
        if edit.delete {
            ensure!(
                edit.https.is_none()
                    && edit.strip_prefix.is_none()
                    && edit.chunked_response.is_none()
                    && edit.method_policy.is_none()
                    && edit.upstream.is_empty()
                    && edit.retry.is_none()
                    && edit.error_page.is_none()
                    && edit.upstream_method.is_none()
                    && edit.upgrade_protocol.is_none()
                    && edit.cookie_field.is_empty()
                    && edit.request_field.is_empty()
                    && edit.read_timeout_ms.is_none()
                    && edit.connect_timeout_ms.is_none(),
                "delete conflicts with route changes"
            );
            let i = idx.context("site does not exist")?;
            if let Some(prefix) = edit.prefix {
                let routes = &mut self.sites[i].routes;
                let at = routes
                    .iter()
                    .position(|r| r.prefix == prefix)
                    .context("route does not exist")?;
                routes.remove(at);
            } else {
                self.sites.remove(i);
            }
            return Ok(());
        }
        let site = match idx {
            Some(i) => &mut self.sites[i],
            None => {
                self.sites.push(Site {
                    host,
                    https: Https::Auto,
                    method_policy: MethodPolicy::Token,
                    routes: vec![],
                });
                self.sites.last_mut().unwrap()
            }
        };
        if let Some(policy) = edit.https {
            site.https = policy;
        }
        if let Some(policy) = edit.method_policy {
            site.method_policy = policy;
        }
        let prefix = edit.prefix.unwrap_or_else(|| "/".into());
        let route = match site.routes.iter().position(|r| r.prefix == prefix) {
            Some(i) => &mut site.routes[i],
            None => {
                site.routes.push(Route {
                    prefix,
                    strip_prefix: false,
                    chunked_response: false,
                    upstreams: vec![],
                    connect_timeout_ms: connect_default(),
                    read_timeout_ms: None,
                    retry: Retry::Off,
                    error_page: None,
                    upstream_method: None,
                    upgrade_protocol: None,
                    cookie_fields: vec![],
                    request_fields: vec![],
                });
                site.routes.last_mut().unwrap()
            }
        };
        if let Some(strip) = edit.strip_prefix {
            route.strip_prefix = strip;
        }
        if let Some(chunked) = edit.chunked_response {
            route.chunked_response = chunked;
        }
        if !edit.upstream.is_empty() {
            route.upstreams = edit.upstream;
        }
        if let Some(ms) = edit.connect_timeout_ms {
            route.connect_timeout_ms = ms;
        }
        if let Some(ms) = edit.read_timeout_ms {
            route.read_timeout_ms = (ms != 0).then_some(ms);
        }
        if let Some(retry) = edit.retry {
            route.retry = retry;
        }
        if let Some(value) = edit.upstream_method {
            route.upstream_method = if value == "off" {
                None
            } else {
                Some(value.try_into()?)
            };
        }
        if let Some(protocol) = edit.upgrade_protocol {
            route.upgrade_protocol = (protocol != "off").then_some(protocol);
        }
        replace_fields(&mut route.cookie_fields, edit.cookie_field)?;
        replace_fields(&mut route.request_fields, edit.request_field)?;
        if let Some(page) = edit.error_page {
            route.error_page = if page == "off" {
                None
            } else {
                Some(ErrorPage::parse(&page)?)
            };
        }
        Ok(())
    }

    pub fn compile(mut self, settings: &Settings) -> Result<Self> {
        ensure!(self.schema_version == 1, "unsupported schema_version");
        ensure!(self.sites.len() <= 128, "too many sites");
        let mut names = BTreeSet::new();
        let mut total = 0;
        for (i, s) in self.sites.iter_mut().enumerate() {
            s.host = routing::pattern(&s.host).with_context(|| format!("sites[{i}].host"))?;
            ensure!(names.insert(s.host.clone()), "duplicate sites[{i}].host");
            match s.https {
                Https::Auto => ensure!(
                    !s.host.starts_with('*')
                        && s.host.contains('.')
                        && settings.directory.is_some()
                        && settings.https.is_some()
                        && (settings.role == Role::Follower || settings.accept_terms),
                    "sites[{i}] requires exact name, HTTPS, directory and issuer terms"
                ),
                Https::Local => {
                    ensure!(settings.http.ip().is_loopback(), "local requires loopback")
                }
                Https::Front => {
                    ensure!(
                        !settings.ingress.trust.is_empty(),
                        "front requires trusted ingress"
                    )
                }
                Https::Provided => ensure!(settings.https.is_some(), "provided requires HTTPS"),
            }
            ensure!(!s.routes.is_empty(), "sites[{i}].routes is empty");
            let mut paths = BTreeSet::new();
            for (j, r) in s.routes.iter_mut().enumerate() {
                let at = format!("sites[{i}].routes[{j}]");
                let p = &r.prefix;
                ensure!(
                    r.cookie_fields.len() <= 16 && r.request_fields.len() <= 16,
                    "{at}: too many field mappings"
                );
                let mut requests = BTreeSet::new();
                let mut responses = BTreeSet::new();
                for rule in &r.cookie_fields {
                    let fields = match rule.source {
                        CookieSource::Request => &mut requests,
                        CookieSource::Response => &mut responses,
                    };
                    ensure!(
                        fields.insert(rule.field.as_str()),
                        "{at}: duplicate cookie destination"
                    );
                }
                for rule in &r.request_fields {
                    ensure!(
                        requests.insert(rule.field.as_str()),
                        "{at}: duplicate request destination"
                    );
                }
                ensure!(
                    !requests.contains(settings.ingress.client_ip_header.as_str()),
                    "{at}: destination conflicts with client address field"
                );
                // Disallow chains so the output never depends on edit order.
                for rule in &r.request_fields {
                    if let RequestInput::Header(name) = &rule.input {
                        ensure!(
                            !requests.contains(name.as_str()),
                            "{at}: cannot copy a mapped field"
                        );
                    }
                }
                ensure!(
                    routing::valid_path(p)
                        && (p == "/" || !p.ends_with('/'))
                        && !p.contains(['?', '#'])
                        && p.parse::<hyper::http::uri::PathAndQuery>().is_ok()
                        && paths.insert(p.clone()),
                    "{at}.prefix invalid or duplicate"
                );
                ensure!(
                    !r.strip_prefix || p != "/",
                    "{at}.strip_prefix requires a non-root prefix"
                );
                ensure!(
                    (1..=30000).contains(&r.connect_timeout_ms),
                    "{at}.connect_timeout_ms out of range"
                );
                ensure!(
                    r.read_timeout_ms
                        .is_none_or(|ms| (1..=3_600_000).contains(&ms)),
                    "{at}.read_timeout_ms out of range"
                );
                if let Some(protocol) = &mut r.upgrade_protocol {
                    protocol.make_ascii_lowercase();
                    // Both parts use the HTTP token grammar. A second slash
                    // is invalid in the version, as is an empty token.
                    let mut parts = protocol.splitn(2, '/');
                    let name = parts.next().unwrap();
                    ensure!(
                        protocol.len() <= 128
                            && HeaderName::try_from(name).is_ok()
                            && !matches!(name, "h2c" | "h2" | "websocket" | "off")
                            && parts.next().is_none_or(|v| HeaderName::try_from(v).is_ok()),
                        "{at}.upgrade_protocol must be a distinct protocol name with an optional version"
                    );
                }
                ensure!(!r.upstreams.is_empty(), "{at}.upstreams empty");
                if let Some(page) = &mut r.error_page {
                    page.validate()
                        .with_context(|| format!("{at}.error_page"))?;
                }
                let mut origins = BTreeSet::new();
                for (k, u) in r.upstreams.iter_mut().enumerate() {
                    *u = origin(u, settings).with_context(|| format!("{at}.upstreams[{k}]"))?;
                    ensure!(origins.insert(u.clone()), "{at} duplicate upstream");
                    total += 1;
                }
            }
            s.routes.sort_by(|a, b| a.prefix.cmp(&b.prefix));
        }
        ensure!(
            total <= 256 && serde_json::to_vec(&self)?.len() <= 131072,
            "configuration exceeds limits"
        );
        self.sites.sort_by(|a, b| a.host.cmp(&b.host));
        Ok(self)
    }
}

fn origin(raw: &str, settings: &Settings) -> Result<String> {
    let (scheme, authority) = raw.split_once("://").context("expected origin URL")?;
    let default = match scheme {
        "http" => 80,
        "https" => 443,
        _ => bail!("unsupported scheme"),
    };
    let a = authority.strip_suffix('/').unwrap_or(authority);
    ensure!(
        !a.contains(['/', '?', '#', '@', '\\']),
        "only an origin with no credentials is allowed"
    );
    let (name, port) = if let Some((name, p)) = a.rsplit_once(':').filter(|_| !a.ends_with(']')) {
        ensure!(p.bytes().all(|x| x.is_ascii_digit()), "invalid port");
        (name, p.parse::<u16>()?)
    } else {
        (a, default)
    };
    ensure!(port > 0, "zero port");
    let name = if let Ok(ip) = name
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(name)
        .parse::<IpAddr>()
    {
        ensure!(
            ip.is_ipv6() == name.starts_with('['),
            "IPv6 origins require brackets"
        );
        ensure!(
            settings.permits(SocketAddr::new(ip, port)),
            "target denied by process policy"
        );
        match ip {
            IpAddr::V6(_) => format!("[{ip}]"),
            _ => ip.to_string(),
        }
    } else {
        routing::host(name)?
    };
    Ok(format!("{scheme}://{name}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Process {
        #[command(flatten)]
        settings: Settings,
    }

    #[test]
    fn ingress_policy() {
        let defaults = Process::parse_from(["test"]).settings.ingress;
        assert_eq!(defaults.client_ip_header, "x-forwarded-for");
        assert!(!defaults.single_hop && defaults.trust.is_empty());
        assert!(Process::try_parse_from(["test", "--single-hop"]).is_err());
        assert!(Process::try_parse_from(["test", "--client-ip-header", "X-Real-IP"]).is_err());
        for key in [
            "Host",
            "X-",
            "X-Bad Name",
            "X-Forwarded-Proto",
            "X-Accel-Redirect",
        ] {
            assert!(address_field(key).is_err());
        }
        assert_eq!(address_field("X-Real-IP").unwrap(), "x-real-ip");
    }

    #[test]
    fn canonical_origin_and_policy() {
        let process = Process::parse_from(["test"]).settings;
        assert_eq!(
            origin("https://BÜCHER.test./", &process).unwrap(),
            "https://xn--bcher-kva.test:443"
        );
        assert_eq!(origin("http://[::1]", &process).unwrap(), "http://[::1]:80");
        for bad in [
            "http://[127.0.0.1]",
            "http://::1:3000",
            "http://127.0.0.1:8080",
            "http://127.0.0.1:0",
            "http://127.0.0.1?",
            "ftp://app.test",
            "https://user@app.test",
        ] {
            assert!(origin(bad, &process).is_err(), "{bad}");
        }
    }

    #[test]
    fn error_page_policy() {
        let settings = Process::parse_from(["test"]).settings;
        let document: Document =
            serde_json::from_str(include_str!("../examples/local.json")).unwrap();
        assert!(
            !serde_json::to_string(&document)
                .unwrap()
                .contains("error_page")
        );
        for (status, path) in [
            (499, "/error"),
            (600, "/error"),
            (502, "https://other.test"),
            (502, "//other.test"),
            (502, "/has a space"),
            (502, "/error?x=1"),
            (502, "/error#part"),
        ] {
            let mut candidate = document.clone();
            candidate.sites[0].routes[0].error_page = Some(ErrorPage::Fetch {
                status,
                path: path.into(),
            });
            assert!(candidate.compile(&settings).is_err(), "{status} {path}");
        }
        for input in ["399=text:bad", "401,401=text:bad", "601=text:bad"] {
            assert!(ErrorPage::parse(input).unwrap().validate().is_err());
        }
    }

    #[test]
    fn canonical_collisions_and_route_edits() {
        let settings = Process::parse_from(["test"]).settings;
        let document: Document =
            serde_json::from_str(include_str!("../examples/local.json")).unwrap();
        let mut invalid = document.clone();
        let mut other = document.sites[0].clone();
        other.host = "DEMO.TEST.".into();
        invalid.sites.push(other);
        assert!(invalid.compile(&settings).is_err());
        let mut invalid = document.clone();
        invalid.sites[0].routes[0]
            .upstreams
            .push("http://127.0.0.1:3000/".into());
        assert!(invalid.compile(&settings).is_err());
        let mut updated = document.clone();
        updated
            .edit(Edit {
                host: "demo.test".into(),
                https: None,
                method_policy: None,
                prefix: Some("/v1".into()),
                strip_prefix: Some(true),
                chunked_response: Some(true),
                upstream: vec!["http://127.0.0.1:4000".into()],
                connect_timeout_ms: Some(50),
                read_timeout_ms: Some(1500),
                retry: Some(Retry::ConnectOnce),
                error_page: None,
                upstream_method: None,
                upgrade_protocol: None,
                cookie_field: vec![],
                request_field: vec![],
                delete: false,
            })
            .unwrap();
        let updated = updated.compile(&settings).unwrap();
        assert_eq!(updated.sites[0].https, Https::Local);
        assert_eq!(updated.sites[0].routes[0], document.sites[0].routes[0]);
        assert_eq!(updated.sites[0].routes[1].connect_timeout_ms, 50);
        assert_eq!(updated.sites[0].routes[1].read_timeout_ms, Some(1500));
        assert!(updated.sites[0].routes[1].strip_prefix);
        assert!(updated.sites[0].routes[1].chunked_response);
    }
}
