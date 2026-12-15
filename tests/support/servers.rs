//! Start real loopback servers for comparison tests. The caller owns the workload.
use super::{Ca, Node, TempDir, binary, digest, finish, port, request, signal, tempdir, wait};
use openssl::x509::X509;
use rustix::process::{Pid, Signal, kill_process_group};
use std::{
    collections::BTreeMap,
    env,
    fmt::Write,
    fs::{self, OpenOptions},
    net::TcpStream,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
};

#[derive(Clone)]
pub struct Target {
    pub name: &'static str,
    pub binary: PathBuf,
}

pub fn binaries() -> Vec<Target> {
    let mut targets = Vec::new();
    for (name, key) in [
        ("nginx", "VIBEGRESS_TEST_NGINX"),
        ("caddy", "VIBEGRESS_TEST_CADDY"),
    ] {
        if let Some(path) = env::var_os(key) {
            targets.push(Target {
                name,
                binary: fs::canonicalize(path).unwrap_or_else(|e| panic!("{key}: {e}")),
            });
        }
    }
    assert_ne!(
        targets.len(),
        1,
        "set both VIBEGRESS_TEST_NGINX and VIBEGRESS_TEST_CADDY"
    );
    targets.push(Target {
        name: "vibegress",
        binary: binary(),
    });
    targets
}

pub fn comparisons() -> Vec<Target> {
    let targets = binaries();
    assert_eq!(
        targets.len(),
        3,
        "set VIBEGRESS_TEST_NGINX and VIBEGRESS_TEST_CADDY for comparison"
    );
    targets
}

pub fn credentials(
    directory: &Path,
    host: &str,
    ca: &Ca,
    rsa_only: bool,
) -> (PathBuf, PathBuf, String) {
    fs::create_dir_all(directory).unwrap();
    // The pinned Test::Nginx::HTTP3 client offers only RSA-PSS signatures.
    let (cert, key) = if rsa_only {
        ca.issue_rsa(host)
    } else {
        ca.issue(host)
    };
    let der = X509::from_pem(cert.as_bytes()).unwrap().to_der().unwrap();
    let chain = directory.join("chain.pem");
    let secret = directory.join("key.pem");
    for (path, data) in [(&chain, cert), (&secret, key)] {
        let pending = path.with_extension("new");
        fs::write(&pending, data).unwrap();
        fs::rename(pending, path).unwrap();
    }
    (chain, secret, digest(der))
}

fn check_log(path: &Path) {
    let contents = fs::read(path).unwrap();
    let log = String::from_utf8_lossy(&contents);
    for marker in ["[alert]", "panicked at", "panic:", "Sanitizer"] {
        assert!(
            !log.contains(marker),
            "{} contains {marker}",
            path.display()
        );
    }
}

fn log_tail(root: &Path) -> String {
    let mut tail = String::new();
    for name in ["log", "errors.log"] {
        if let Ok(data) = fs::read(root.join(name)) {
            tail.push_str(&String::from_utf8_lossy(
                &data[data.len().saturating_sub(800)..],
            ));
        }
    }
    tail
}

/// A foreground NGINX or Caddy instance with isolated state and config.
pub struct Reference {
    target: Target,
    root: PathBuf,
    admin: u16,
    child: Child,
}

impl Reference {
    fn command(target: &Target, root: &Path) -> Command {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("log"))
            .unwrap();
        let mut cmd = Command::new(&target.binary);
        cmd.current_dir(root)
            .env("HOME", root)
            .env("XDG_DATA_HOME", root)
            .env("XDG_CONFIG_HOME", root)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .process_group(0);
        cmd
    }

    pub fn start(target: &Target, root: &Path, admin: u16, config: &str) -> Self {
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(root.join("config"), config).unwrap();
        let mut cmd = Self::command(target, root);
        match target.name {
            "nginx" => cmd
                .arg("-p")
                .arg(root)
                .arg("-c")
                .arg(root.join("config"))
                .args(["-g", "daemon off;"]),
            "caddy" => cmd.args(["run", "--config", "config", "--adapter", "caddyfile"]),
            _ => panic!("unknown reference {}", target.name),
        };
        let child = cmd.spawn().unwrap();
        Self {
            target: target.clone(),
            root: root.to_owned(),
            admin,
            child,
        }
    }

    pub fn check(&mut self) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!(
                "{} exited {status}: {}",
                self.target.name,
                log_tail(&self.root)
            );
        }
    }

    // The Linux comparison config uses one NGINX worker. A successful reply
    // from the new config can precede the old worker closing its listeners.
    pub fn wait_for_pool_worker(&mut self) -> Option<String> {
        if self.target.name != "nginx" {
            return None;
        }
        let pid = self.child.id();
        let children = format!("/proc/{pid}/task/{pid}/children");
        let mut worker = None;
        wait(12, || {
            self.check();
            let ids = fs::read_to_string(&children).unwrap();
            let mut ids = ids.split_whitespace();
            worker = ids.next().map(str::to_owned);
            worker.is_some() && ids.next().is_none()
        });
        worker
    }

    pub fn reload(&mut self, config: &str, force: bool) {
        self.check();
        fs::write(self.root.join("config"), config).unwrap();
        if self.target.name == "nginx" {
            signal(&self.child, Signal::HUP);
        } else {
            let mut cmd = Self::command(&self.target, &self.root);
            cmd.args([
                "reload",
                "--config",
                "config",
                "--adapter",
                "caddyfile",
                "--address",
            ])
            .arg(format!("127.0.0.1:{}", self.admin));
            if force {
                cmd.arg("--force");
            }
            let status = finish(&mut cmd.spawn().unwrap(), 10);
            assert!(
                status.success(),
                "reload {status}: {}",
                log_tail(&self.root)
            );
        }
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        let nginx = self.target.name == "nginx";
        if thread::panicking() {
            // Reap the test-owned process group, including NGINX workers.
            if matches!(self.child.try_wait(), Ok(None)) {
                let _ = kill_process_group(Pid::from_child(&self.child), Signal::KILL);
                let _ = self.child.wait();
            }
            eprintln!("{}", log_tail(&self.root));
            return;
        }
        if self.child.try_wait().unwrap().is_none() {
            signal(&self.child, if nginx { Signal::QUIT } else { Signal::TERM });
        }
        let status = finish(&mut self.child, 10);
        assert!(
            status.success(),
            "{} exited {status}: {}",
            self.target.name,
            log_tail(&self.root)
        );
        check_log(&self.root.join("log"));
        if nginx {
            check_log(&self.root.join("errors.log"));
        }
    }
}

#[derive(Default)]
pub struct Profile<'a> {
    pub profile: &'a str,
    pub origin_ca: Option<&'a Path>,
    pub nginx_pair: Option<&'a Path>,
    pub client_ca: Option<&'a Ca>,
    pub access: Option<&'a Path>,
}

// The same input/output pairs drive all three configuration formats.
pub const MULTI_FIELDS: &[(&str, &str)] = &[
    ("Foo", "X-Foo"),
    ("Host", "X-HTTP-Host"),
    ("Host", "X-Host"),
    ("User-Agent", "X-User-Agent"),
    ("Referer", "X-Referer"),
    ("Via", "X-Via"),
    ("Content-Length", "X-Content-Length"),
    ("Content-Type", "X-Content-Type"),
];

type Fields = &'static [(&'static str, &'static str)];

struct Config {
    profile: String,
    origin_ca: Option<PathBuf>,
    nginx_pair: Option<PathBuf>,
    tls: bool,
    access: Option<PathBuf>,
    routes: BTreeMap<String, String>,
}

impl Config {
    fn quic(&self) -> bool {
        matches!(
            self.profile.as_str(),
            "trailers" | "h3_flow" | "h3_cancel" | "h3_fields" | "h3_underscore" | "h3_keep"
        )
    }

    fn client_ip(&self) -> Option<&'static str> {
        match self.profile.as_str() {
            "realip" => Some("X-Real-IP"),
            "realip_custom" => Some("X-Real-IP-Custom"),
            "nearest" | "recursive" | "peer_addr" | "peer_port" => Some("X-Forwarded-For"),
            _ => None,
        }
    }

    fn trusted(&self) -> &'static [&'static str] {
        match self.profile.as_str() {
            "peer_addr" => &["127.0.0.1/32", "192.0.2.1/32"],
            "peer_port" => &["127.0.0.1/32"],
            _ => &["127.0.0.1/32", "10.0.1.0/24"],
        }
    }

    fn peer_fields(&self) -> bool {
        matches!(self.profile.as_str(), "peer_addr" | "peer_port")
    }

    fn cookie_fields(&self) -> (Fields, Fields) {
        match self.profile.as_str() {
            "upstream_cookie" => (&[], &[("tc", "X-Upstream-Cookie")]),
            "h3_fields" => (
                &[("a", "X-Cookie-a"), ("c", "X-Cookie-c")],
                &[("a", "X-UC-a"), ("c", "X-UC-c")],
            ),
            "multi" => (
                &[
                    ("foo", "X-Cookie-Foo"),
                    ("bar", "X-Cookie-Bar"),
                    ("bazz", "X-Cookie-Bazz"),
                    ("qux", "X-Cookie-Qux"),
                ],
                &[
                    ("foo", "X-Upstream-Cookie-Foo"),
                    ("bar", "X-Upstream-Cookie-Bar"),
                    ("bazz", "X-Upstream-Cookie-Bazz"),
                ],
            ),
            _ => (&[], &[]),
        }
    }

    fn serve(&self, root: &Path, ca: Option<&Ca>) -> Node {
        let mut args = Vec::new();
        if let Some(origin) = &self.origin_ca
            && ca.is_none()
        {
            args.extend(["--ca", origin.to_str().unwrap()]);
        }
        if self.quic() {
            args.push("--http3");
        }
        if matches!(
            self.profile.as_str(),
            "chunked"
                | "extra_chunks"
                | "extra_data"
                | "noclose"
                | "multi"
                | "reuse"
                | "uri"
                | "unfinished"
        ) {
            args.push("--http10");
        }
        if let Some(field) = self.client_ip() {
            for net in self.trusted() {
                args.extend(["--trust", *net]);
            }
            if field != "X-Forwarded-For" {
                args.extend(["--client-ip-header", field]);
            }
            if self.profile != "recursive" {
                args.push("--single-hop");
            }
        }
        if matches!(
            self.profile.as_str(),
            "framing" | "extra_data" | "unfinished"
        ) {
            // Each invalid response must be received from the origin.
            args.extend(["--max-fails", "0"]);
        }
        let mut node = Node::new(root, "state", &args, ca);
        node.start();
        for (host, url) in &self.routes {
            if let Some(ca) = ca {
                credentials(
                    &node.state.join("provided").join(host),
                    host,
                    ca,
                    self.quic(),
                );
            }
            self.publish(&node, host, url);
            if self.tls {
                wait(12, || node.cert(host)["state"] == "ready");
            }
        }
        node
    }

    fn publish(&self, node: &Node, host: &str, url: &str) {
        let mut args = vec!["--https", if self.tls { "provided" } else { "local" }];
        let (request, response) = self.cookie_fields();
        let mut cookies = Vec::new();
        for (side, fields) in [("request", request), ("response", response)] {
            for (key, name) in fields {
                cookies.push(format!("{side}:{key}={name}"));
            }
        }
        for field in &cookies {
            args.extend(["--cookie-field", field]);
        }
        let mut mapped = Vec::new();
        if self.profile == "multi" {
            for (key, field) in MULTI_FIELDS {
                mapped.push(format!("header:{key}={field}"));
            }
            for field in &mapped {
                args.extend(["--request-field", field]);
            }
        }
        match self.profile.as_str() {
            "chunked" | "extra_chunks" => args.extend(["--read-timeout-ms", "1000"]),
            "noclose" | "websocket" => args.extend(["--read-timeout-ms", "2000"]),
            "upgrade" => args.extend(["--read-timeout-ms", "2000", "--upgrade-protocol", "foo"]),
            "upgrade_reload" => args.extend(["--upgrade-protocol", "foo"]),
            "unfinished" => args.extend(["--chunked-response", "true"]),
            "peer_addr" | "peer_port" => args.extend([
                "--request-field",
                "peer-ip=X-Peer-IP",
                "--request-field",
                "peer-port=X-Peer-Port",
                "--error-page",
                "502=/index.html",
            ]),
            "text" => args.extend(["--error-page", "401,500=text:intercepted\n"]),
            "fetch" => args.extend(["--error-page", "502=/good"]),
            "reset" => args.extend(["--method-policy", "uppercase-or-close"]),
            _ => {}
        }
        node.apply(&node.plan(host, url, &args));
        if self.profile == "unfinished" {
            args.extend(["--prefix", "/un", "--strip-prefix", "true"]);
            node.apply(&node.plan(host, url, &args));
        }
        if self.profile == "noclose" {
            node.apply(&node.plan(
                host,
                url,
                &["--prefix", "/uselen", "--read-timeout-ms", "10000"],
            ));
        }
        if self.profile == "methods" {
            for (prefix, method) in [
                ("/const", "POST"),
                ("/var", "method=POST,PUT"),
                ("/parent", "POST"),
            ] {
                node.apply(&node.plan(
                    host,
                    url,
                    &["--prefix", prefix, "--upstream-method", method],
                ));
            }
        }
    }

    fn nginx_locations(&self, url: &str) -> String {
        let (request, response) = self.cookie_fields();
        if let Some(field) = self.client_ip() {
            let recursive = if self.profile == "recursive" {
                "on"
            } else {
                "off"
            };
            let mut trust = String::new();
            for net in self.trusted() {
                writeln!(trust, "set_real_ip_from {net};").unwrap();
            }
            let metadata = if self.peer_fields() {
                r#"proxy_set_header X-Peer-IP $realip_remote_addr;
                proxy_set_header X-Peer-Port $realip_remote_port;
                proxy_intercept_errors on;
                error_page 502 = /index.html;"#
            } else {
                ""
            };
            return format!(
                r#"
            {trust}
            real_ip_header {field};
            real_ip_recursive {recursive};
            location / {{
                {metadata}
                proxy_set_header X-Forwarded-For $remote_addr;
                proxy_pass {url};
            }}"#
            );
        }
        if !request.is_empty() || !response.is_empty() {
            let mut fields = String::from("proxy_set_header Host $http_host; ");
            for (key, field) in request {
                write!(fields, "proxy_set_header {field} $cookie_{key}; ").unwrap();
            }
            for (key, field) in response {
                write!(fields, "add_header {field} $upstream_cookie_{key}; ").unwrap();
            }
            if self.profile == "multi" {
                fields.push_str("proxy_set_header Cookie $http_cookie;");
                for (key, field) in MULTI_FIELDS {
                    let variable = match *key {
                        "Host" if *field == "X-Host" => "host".to_owned(),
                        "Content-Length" => "content_length".to_owned(),
                        "Content-Type" => "content_type".to_owned(),
                        _ => format!("http_{}", key.to_ascii_lowercase().replace('-', "_")),
                    };
                    write!(fields, "proxy_set_header {field} ${variable};").unwrap();
                }
            }
            return format!("location / {{ {fields} proxy_pass {url}; }}");
        }
        match self.profile.as_str() {
            "extra_chunks" => format!(
                r#"
            proxy_buffer_size 128;
            proxy_buffers 4 128;
            proxy_read_timeout 1s;
            location / {{ proxy_pass {url}; proxy_buffering on; }}"#
            ),
            "extra_data" => format!(
                r#"
            location / {{ proxy_pass {url}; proxy_buffering on; }}
            location /unbuf/ {{ proxy_pass {url}; proxy_buffering off; }}"#
            ),
            "unfinished" => format!(
                r#"
            sub_filter foo bar;
            sub_filter_types *;
            location / {{ proxy_pass {url}; proxy_buffering on; }}
            location /un/ {{ proxy_pass {url}/; proxy_buffering off; }}"#
            ),
            "reuse" => String::from(
                r#"
            proxy_set_header Connection "";
            location / { proxy_pass http://backend; proxy_buffering on; }
            location /unbuffered/ { proxy_pass http://backend; proxy_buffering off; }"#,
            ),
            "uri" => String::from(
                r#"location / {
                    add_header X-URI "x $uri x";
                    add_header X-Args "y $args y";
                    add_header X-Request-URI "z $request_uri z";
                    return 204;
                }"#,
            ),
            "upgrade_reload" => format!(
                r#"location / {{
                    proxy_pass {url};
                    proxy_set_header Upgrade foo;
                    proxy_set_header Connection Upgrade;
                    proxy_buffering on;
                }}"#
            ),
            "websocket" | "upgrade" => format!(
                r#"location / {{
                    proxy_pass {url};
                    proxy_http_version 1.1;
                    proxy_set_header Upgrade $http_upgrade;
                    proxy_set_header Connection "Upgrade";
                    proxy_buffering on;
                    proxy_request_buffering on;
                    proxy_read_timeout 2s;
                    send_timeout 2s;
                }}"#
            ),
            "noclose" => format!(
                r#"
            location / {{ proxy_read_timeout 2s; proxy_pass {url}; }}
            location /uselen {{ proxy_read_timeout 10s; proxy_pass {url}; }}"#
            ),
            "chunked" => format!(
                r#"
            proxy_read_timeout 1s;
            location / {{ proxy_pass {url}; proxy_buffering on; }}
            location /nobuffering {{ proxy_pass {url}; proxy_buffering off; }}"#
            ),
            "methods" => format!(
                r#"
            location /preserve {{ proxy_pass {url}; }}
            location /const {{ proxy_pass {url}; proxy_method POST; }}
            location /var {{ proxy_pass {url}; proxy_method $arg_method; }}
            location /parent {{
                proxy_method POST;
                location /parent/child {{ proxy_pass {url}; }}
            }}"#
            ),
            "trailers" => format!(
                r#"
            proxy_pass_trailers on;
            proxy_set_header Connection "te, close";
            proxy_set_header TE "trailers";
            location / {{ proxy_pass {url}; proxy_buffering on; }}
            location /nobuffering {{ proxy_pass {url}/; proxy_buffering off; }}"#
            ),
            "h3_flow" => format!(
                r#"
            proxy_buffering on;
            proxy_buffer_size 4k;
            proxy_buffers 8 4k;
            location / {{ proxy_max_temp_file_size 4k; proxy_pass {url}; }}
            location /off/ {{ proxy_max_temp_file_size 0; proxy_pass {url}; }}"#
            ),
            "text" => format!(
                r#"
            location / {{
                proxy_pass {url};
                proxy_intercept_errors on;
                error_page 401 500 /intercepted;
            }}
            location = /intercepted {{ return 200 "intercepted\n"; }}"#
            ),
            "fetch" => format!(
                r#"
            location / {{
                proxy_pass {url};
                proxy_intercept_errors on;
                error_page 502 = /pass;
            }}
            location /pass {{
                proxy_request_buffering on;
                proxy_pass {url}/good;
            }}"#
            ),
            profile => {
                let suffix = match profile {
                    "h3_underscore" => "underscores_in_headers on;",
                    "h3_keep" => "ignore_invalid_headers off;",
                    "reset" => {
                        "lingering_close off; error_page 400 = /close; location = /close { return 444; }"
                    }
                    _ => "",
                };
                format!("location / {{ proxy_pass {url}; }} {suffix}")
            }
        }
    }

    fn nginx(&self, root: &Path, endpoint: u16) -> String {
        let mut listen = format!("listen 127.0.0.1:{endpoint}");
        let mut tls = String::new();
        if let Some(pair) = &self.nginx_pair {
            let pair = pair.display();
            write!(listen, " ssl; listen [::1]:{endpoint} ssl").unwrap();
            write!(tls, "ssl_certificate {pair}; ssl_certificate_key {pair};").unwrap();
        } else if self.tls {
            listen.push_str(" ssl");
            if self.quic() {
                write!(listen, "; listen 127.0.0.1:{endpoint} quic").unwrap();
            }
            write!(
                tls,
                "http2 on; ssl_certificate {}/chain.pem; ssl_certificate_key {}/key.pem;",
                root.display(),
                root.display()
            )
            .unwrap();
        }
        if let Some(origin_ca) = &self.origin_ca {
            write!(
                tls,
                "proxy_ssl_verify on; proxy_ssl_server_name on; proxy_ssl_trusted_certificate {};",
                origin_ca.display()
            )
            .unwrap();
        }
        let mut blocks = String::new();
        for (host, url) in &self.routes {
            if self.profile == "reuse" {
                let addr = url.strip_prefix("http://").unwrap();
                writeln!(
                    blocks,
                    "    upstream backend {{ server {addr}; keepalive 1; }}"
                )
                .unwrap();
            }
            let locations = self.nginx_locations(url);
            writeln!(
                blocks,
                "    server {{ {listen}; server_name {host}; {locations} }}"
            )
            .unwrap();
        }
        let access = self.access.as_deref().unwrap_or(Path::new("off")).display();
        let logging = if self.profile == "upgrade" {
            format!(
                r#"log_format upgraded "$bytes_sent $body_bytes_sent $sent_http_connection";
    access_log {access} upgraded;"#
            )
        } else {
            format!("access_log {access};")
        };
        let shutdown = if self.profile == "upgrade_reload" {
            "worker_shutdown_timeout 10ms;"
        } else {
            ""
        };
        let root = root.display();
        format!(
            r#"worker_processes 1;
{shutdown}
pid {root}/nginx.pid;
error_log {root}/errors.log;
events {{ worker_connections 4096; }}
http {{
    {logging}
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    map $http_upgrade $conn {{ default upgrade; '' ''; }}
    proxy_set_header Connection $conn;
    proxy_set_header Upgrade $http_upgrade;
    proxy_buffering off;
    proxy_request_buffering off;
    proxy_read_timeout 30s;
    client_body_timeout 90s;
    proxy_send_timeout 90s;
    {tls}
    server {{ {listen} default_server; access_log off; return 404; }}
{blocks}
}}"#
        )
    }

    fn caddy(&self, root: &Path, endpoint: u16, admin: u16) -> String {
        let mut identity = String::new();
        if self.tls {
            write!(
                identity,
                "tls {}/chain.pem {}/key.pem",
                root.display(),
                root.display()
            )
            .unwrap();
        }
        if let Some(access) = &self.access {
            write!(
                identity,
                "\n    log {{\n        output file {}\n        format json\n    }}",
                access.display()
            )
            .unwrap();
        }
        match self.profile.as_str() {
            "reset" => identity.push_str("\n    @invalid expression `!{http.request.method}.matches('^[A-Z_-]+$')`\n    abort @invalid"),
            "methods" => identity.push_str("\n    @constant path /const /parent/*\n    method @constant POST\n    method /var {query.method}"),
            _ => {}
        }
        let mut ingress = String::new();
        let mut headers = String::new();
        if let Some(field) = self.client_ip() {
            let trusted = self.trusted().join(" ");
            ingress = format!(
                "\n    servers {{\n        trusted_proxies static {trusted}\n        client_ip_headers {field}\n        trusted_proxies_strict\n    }}"
            );
            headers.push_str("header_up X-Forwarded-For {client_ip}");
            if self.peer_fields() {
                headers.push_str("\nheader_up X-Peer-IP {http.request.remote.host}\nheader_up X-Peer-Port {http.request.remote.port}");
            }
        } else {
            for (key, field) in self.cookie_fields().0 {
                writeln!(headers, "header_up {field} {{http.request.cookie.{key}}}").unwrap();
            }
        }
        if self.profile == "multi" {
            for (key, field) in MULTI_FIELDS {
                let value = if *key == "Host" {
                    "http.request.hostport".to_owned()
                } else {
                    format!("http.request.header.{key}")
                };
                writeln!(headers, "header_up {field} {{{value}}}").unwrap();
            }
        }
        let scheme = if self.tls { "https" } else { "http" };
        if self.profile == "unfinished" {
            headers.push_str("header_down -Content-Length");
        }
        let flush = if self.profile == "h3_cancel" {
            ""
        } else {
            "flush_interval -1"
        };
        let trust = self
            .origin_ca
            .as_ref()
            .map(|ca| format!("tls_trust_pool file {}", ca.display()))
            .unwrap_or_default();
        let mut config = format!(
            "{{\n    admin 127.0.0.1:{admin}\n    auto_https off\n    default_bind 127.0.0.1{ingress}\n}}\n"
        );
        for (host, url) in &self.routes {
            let timeout = match self.profile.as_str() {
                "chunked" | "extra_chunks" => {
                    "response_header_timeout 1s\n            read_timeout 1s"
                }
                "noclose" => "response_header_timeout 2s\n            read_timeout 2s",
                "reuse" => "keepalive_idle_conns_per_host 1",
                "websocket" | "upgrade" => "response_header_timeout 2s",
                _ => "response_header_timeout 30s",
            };
            let mut specific = String::new();
            if self.profile == "unfinished" {
                specific.push_str("uri /un/* strip_prefix /un");
            }
            if self.profile == "noclose" {
                write!(
                    specific,
                    r#"reverse_proxy /uselen {url} {{
        {flush}
        transport http {{
            response_header_timeout 10s
            read_timeout 10s
        }}
    }}"#
                )
                .unwrap();
            }
            let intercept = match self.profile.as_str() {
                "text" => r#"@intercept status 401 500
        handle_response @intercept {
            copy_response_headers {
                include WWW-Authenticate
            }
            respond "intercepted
" {rp.status_code}
        }"#
                .to_owned(),
                "peer_addr" | "peer_port" => format!(
                    r#"@bad status 502
        handle_response @bad {{
            rewrite * /index.html
            reverse_proxy {url} {{
                {headers}
            }}
        }}"#
                ),
                "fetch" => format!(
                    r#"@bad status 502
        handle_response @bad {{
            rewrite * /good
            reverse_proxy {url} {{
                method GET
            }}
        }}"#
                ),
                _ => String::new(),
            };
            writeln!(
                config,
                r#"{scheme}://{host}:{endpoint} {{
    {identity}
    {specific}
    reverse_proxy {url} {{
        {flush}
        {headers}
        {intercept}
        transport http {{
            {timeout}
            {trust}
        }}
    }}
}}"#
            )
            .unwrap();
        }
        if !self.tls {
            writeln!(config, "http://:{endpoint} {{\n    respond 404\n}}").unwrap();
        }
        config
    }
}

pub struct Proxy {
    pub port: u16,
    pub node: Option<Node>,
    reference: Option<Reference>,
    config: Config,
    root: TempDir,
}

impl Proxy {
    pub fn error_log(&self) -> String {
        let path = if let Some(node) = &self.node {
            node.log.clone()
        } else if self.root.path().join("errors.log").exists() {
            self.root.path().join("errors.log")
        } else {
            self.root.path().join("log")
        };
        fs::read_to_string(path).unwrap()
    }

    // Translate only logged measurements into the three columns in the
    // original Perl assertion. Never infer totals from the client receipt.
    pub fn upgrade_log(&self) -> String {
        let file = self.config.access.as_ref().unwrap();
        let log = fs::read_to_string(self.node.as_ref().map_or(file, |node| &node.log)).unwrap();
        if !log.starts_with('{') {
            return log;
        }
        let mut lines = String::new();
        for line in log.lines() {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            if entry["status"] != 101 {
                continue;
            }
            let connection = entry["connection"]
                .as_str()
                .or_else(|| entry["resp_headers"]["Connection"][0].as_str())
                .unwrap_or("-")
                .to_ascii_lowercase();
            let body = entry.get("sent").unwrap_or(&entry["size"]);
            writeln!(lines, "{} {body} {connection}", entry["upgrade_sent"]).unwrap();
        }
        lines
    }

    pub fn pid(&self) -> u32 {
        if let Some(node) = &self.node {
            node.child.as_ref().unwrap().id()
        } else {
            self.reference.as_ref().unwrap().child.id()
        }
    }

    pub fn reload(&mut self, host: &str, url: &str) {
        if let Some(node) = &self.node {
            self.config.publish(node, host, url);
        } else {
            let server = self.reference.as_mut().unwrap();
            self.config.routes.insert(host.to_owned(), url.to_owned());
            let text = if server.target.name == "nginx" {
                self.config.nginx(self.root.path(), self.port)
            } else {
                self.config.caddy(self.root.path(), self.port, server.admin)
            };
            server.reload(&text, false);
        }
    }

    pub fn stop(&mut self) {
        if let Some(node) = &mut self.node
            && node.child.is_some()
        {
            node.stop();
            check_log(&node.log);
        }
        self.reference.take();
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        if !thread::panicking() {
            self.stop();
        }
    }
}

pub fn server(target: &Target, sites: &[(&str, &str)], options: Profile<'_>) -> Proxy {
    let root = tempdir().unwrap();
    let config = Config {
        profile: options.profile.to_owned(),
        origin_ca: options.origin_ca.map(Path::to_owned),
        nginx_pair: options.nginx_pair.map(Path::to_owned),
        access: if options.profile == "upgrade" {
            Some(root.path().join("upgrade.log"))
        } else {
            options.access.map(Path::to_owned)
        },
        tls: options.client_ca.is_some(),
        routes: sites
            .iter()
            .map(|(host, url)| (host.to_string(), url.to_string()))
            .collect(),
    };
    if target.name == "vibegress" {
        let node = config.serve(root.path(), options.client_ca);
        let endpoint = if config.tls { node.tls } else { node.port };
        return Proxy {
            port: endpoint,
            node: Some(node),
            reference: None,
            config,
            root,
        };
    }
    let endpoint = port();
    let mut admin = port();
    while admin == endpoint {
        admin = port();
    }
    if let Some(ca) = options.client_ca {
        credentials(root.path(), "localhost", ca, config.quic());
    }
    let text = if target.name == "nginx" {
        config.nginx(root.path(), endpoint)
    } else {
        config.caddy(root.path(), endpoint, admin)
    };
    let mut reference = Reference::start(target, root.path(), admin, &text);
    wait(12, || {
        reference.check();
        TcpStream::connect(("127.0.0.1", endpoint)).is_ok()
    });
    if !config.tls && config.nginx_pair.is_none() {
        assert_eq!(request(endpoint, "unknown.test", "/").status, 404);
    }
    Proxy {
        port: endpoint,
        node: None,
        reference: Some(reference),
        config,
        root,
    }
}
