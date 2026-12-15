//! Issue and reuse real ACME certificates against a private Pebble HTTP-01 validator.
use crate::support::*;
use rustix::process::Signal;
use std::{
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

struct Running(Child);

impl Running {
    fn start(command: &mut Command) -> Self {
        Self(command.spawn().unwrap())
    }

    fn check(&mut self) {
        assert_eq!(self.0.try_wait().unwrap(), None, "premature process exit");
    }

    fn stop(mut self) {
        self.check();
        signal(&self.0, Signal::TERM);
        finish(&mut self.0, 10);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // Failed assertions must still release the private ACME and DNS listeners.
        if self.0.try_wait().is_ok_and(|s| s.is_none()) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn tool(variable: &str) -> PathBuf {
    let path = env::var_os(variable).unwrap_or_else(|| panic!("set {variable} to the binary path"));
    fs::canonicalize(path).unwrap_or_else(|e| panic!("invalid {variable} path: {e}"))
}

fn get(socket: &mut Tls, host: &str, path: &str) -> Vec<u8> {
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let response = read_response(socket);
    assert_eq!(response.status, 200);
    response.body
}

fn compare_issuer(root: &Path, target: Target, ca: &Ca, dns: u16, http: u16, app: &Origin) {
    let name = target.name;
    let dir = root.join(name);
    let host = format!("{name}.test");
    let tls = port();
    let issuer = format!("{}/dir", ca.url);
    let trust = ca.root.display();
    let upstream = &app.url;
    let config = if name == "caddy" {
        format!(
            r#"{{
    admin off
    default_bind 127.0.0.1
    http_port {http}
    https_port {tls}
    servers {{
        protocols h1 h2
    }}
}}
https://{host}:{tls} {{
    tls {{
        issuer acme {issuer} {{
            trusted_roots {trust}
            disable_tlsalpn_challenge
            alt_http_port {http}
        }}
    }}
    reverse_proxy {upstream}
}}
"#
        )
    } else {
        let module = tool("VIBEGRESS_TEST_NGINX_ACME");
        format!(
            r#"load_module {module};
worker_processes 1;
pid {dir}/nginx.pid;
error_log {dir}/errors.log;
events {{ worker_connections 4096; }}
http {{
    access_log off;
    resolver 127.0.0.1:{dns} ipv6=off;
    acme_issuer local {{
        uri {issuer};
        state_path {dir}/state;
        challenge http-01;
        ssl_trusted_certificate {trust};
        accept_terms_of_service;
    }}
    acme_shared_zone zone=local:1M;
    server {{
        listen 127.0.0.1:{http};
        server_name {host};
        location / {{ return 404; }}
    }}
    server {{
        listen 127.0.0.1:{tls} ssl;
        server_name {host};
        acme_certificate local;
        ssl_certificate $acme_certificate;
        ssl_certificate_key $acme_certificate_key;
        location / {{
            proxy_http_version 1.1;
            proxy_set_header Host $http_host;
            proxy_pass {upstream};
        }}
    }}
}}
"#,
            dir = dir.display(),
            module = module.display()
        )
    };
    let run = || {
        let mut process = Reference::start(&target, &dir, 0, &config);
        let mut leaf = None;
        wait(45, || {
            process.check();
            if let Ok(socket) = tls_connect(tls, &host, &ca.root, false) {
                leaf = Some(digest(&socket.conn.peer_certificates().unwrap()[0]));
            }
            leaf.is_some()
        });
        let mut stream = tls_connect(tls, &host, &ca.root, false).unwrap();
        assert_eq!(get(&mut stream, &host, "/"), app.body);
        leaf.unwrap()
    };
    let issued = run();
    assert_eq!(issued, run(), "{name} replaced its certificate at restart");
    println!("{name} passed Pebble HTTP-01, trusted HTTPS and certificate reuse");
}

#[test]
#[ignore = "requires PEBBLE and CHALLTESTSRV, plus a loopback-only Linux namespace for comparisons"]
fn pebble() {
    let caddy = env::var_os("VIBEGRESS_TEST_CADDY").is_some();
    let nginx = env::var_os("VIBEGRESS_TEST_NGINX").is_some();
    if caddy || nginx {
        let interfaces = fs::read_to_string("/proc/net/dev").expect("Linux network namespace");
        let names: Vec<_> = interfaces
            .lines()
            .skip(2)
            .map(|s| s.split_once(':').unwrap().0.trim())
            .collect();
        assert_eq!(
            names,
            ["lo"],
            "run reference issuers in a loopback-only namespace"
        );
    }
    let temp = tempdir().unwrap();
    let root = temp.path();
    let mut ca = Ca::new(root);
    ca.stop();
    // Only the management and ACME listeners use the test root. Pebble signs site certificates.
    let (chain, key) = ca.issue("localhost");
    let key_path = root.join("pebble.key");
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key_path)
        .unwrap()
        .write_all(key.as_bytes())
        .unwrap();
    let chain_path = root.join("pebble.pem");
    fs::write(&chain_path, chain).unwrap();

    let (listen, management, dns) = (port(), port(), port());
    ca.url = format!("https://localhost:{listen}");
    let mut node = Node::new(root, "state", &[], Some(&ca));
    let directory = node
        .args
        .iter()
        .position(|arg| arg == "--directory")
        .unwrap();
    node.args[directory + 1] = format!("{}/dir", ca.url);
    let config = root.join("pebble.json");
    fs::write(
        &config,
        json!({
            "pebble": {
                "listenAddress":format!("127.0.0.1:{listen}"),
                "managementListenAddress":format!("127.0.0.1:{management}"),
                "certificate":chain_path, "privateKey":key_path,
                "httpPort":node.port, "tlsPort":port(),
                "retryAfter":{"authz":1,"order":1},
                "profiles":{"default":{"description":"Test","validityPeriod":86400}}
            }
        })
        .to_string(),
    )
    .unwrap();
    let start = |cmd: &mut Command| {
        Running::start(
            cmd.env("PEBBLE_VA_NOSLEEP", "1")
                .env("PEBBLE_WFE_NONCEREJECT", "0")
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
    };
    let resolver_address = format!("127.0.0.1:{dns}");
    let mut resolver = start(Command::new(tool("CHALLTESTSRV")).args([
        "-dnsserver",
        &resolver_address,
        "-defaultIPv6",
        "",
        "-management",
        &format!("127.0.0.1:{}", port()),
        "-http01",
        "",
        "-tlsalpn01",
        "",
        "-https01",
        "",
        "-doh",
        "",
    ]));
    let mut issuer = start(
        Command::new(tool("PEBBLE"))
            .arg("-config")
            .arg(&config)
            .args(["-dnsserver", &resolver_address, "-strict"]),
    );
    let mut roots = fs::read(&ca.root).unwrap();
    wait(12, || {
        resolver.check();
        issuer.check();
        let mut socket = match tls_connect(management, "localhost", &ca.root, false) {
            Ok(socket) => socket,
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => return false,
            Err(e) => panic!("Pebble management TLS: {e}"),
        };
        roots.extend(get(&mut socket, "localhost", "/roots/0"));
        true
    });
    fs::write(&ca.root, roots).unwrap();

    let app = Origin::new("pebble-verified");
    let host = "pebble.test";
    node.start();
    node.apply(&node.plan(host, &app.url, &[]));
    let check = |node: &Node| {
        let status = node.cert(host);
        assert!(status["error"].is_null(), "{status}");
        status["fingerprint"].clone()
    };
    wait(35, || check(&node).is_string());
    let fingerprint = check(&node);
    for run in 0..2 {
        if run == 1 {
            node.start();
        }
        assert_eq!(check(&node), fingerprint);
        assert_eq!(node.ready(host), fingerprint.as_str().unwrap());
        let response = node.https(host, "/");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, app.body);
        node.stop();
    }
    println!("Vibegress passed Pebble HTTP-01, trusted HTTPS and certificate reuse");
    if caddy {
        let target = Target {
            name: "caddy",
            binary: tool("VIBEGRESS_TEST_CADDY"),
        };
        compare_issuer(root, target, &ca, dns, node.port, &app);
    }
    if nginx {
        let target = Target {
            name: "nginx",
            binary: tool("VIBEGRESS_TEST_NGINX"),
        };
        compare_issuer(root, target, &ca, dns, node.port, &app);
    }
    issuer.stop();
    resolver.stop();
}
