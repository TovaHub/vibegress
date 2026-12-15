//! Shared origins, certificates, rotation, rollback, HTTP/2 and DNS changes.
use super::compare::{during_stream, percentiles};
use crate::support::*;
use std::{fmt::Write as _, io::Write as _, path::Path, time::Instant};

fn multiplex(socket: Tls, app: &Origin) -> bool {
    let mut h2 = H2::new(socket);
    let paths = ["/x%2Fy?q=1", "/trail", "/empty"];
    app.clear_seen();
    let [get, trail, empty] = paths.map(|path| h2.begin("a.test", path, &[("te", "trailers")]));
    let (response, _) = h2.finish(get);
    let (second, trailers) = h2.finish(trail);
    let (third, _) = h2.finish(empty);
    assert_eq!(
        [response.status, second.status, third.status],
        [200, 200, 204]
    );
    assert_eq!(response.body, app.body);
    assert_eq!(second.body, b"abc");
    assert_eq!(second.all("set-cookie").len(), 2);
    assert!(third.body.is_empty());
    let mut requests: Vec<_> = app.seen().into_iter().map(|s| s.0).collect();
    requests.sort();
    assert_eq!(requests, ["/empty", "/trail", "/x%2Fy?q=1"]);
    trailers.iter().any(|(k, v)| k == "x-end" && v == "done")
}

fn observed(node: &Node, host: &str, fingerprint: &str, app: &Origin) -> bool {
    // Old workers may still accept traffic while a reload is completing.
    let Ok(socket) = node.connect(host, true) else {
        return false;
    };
    let peer = socket.conn.peer_certificates().unwrap();
    if digest(&peer[0]) != fingerprint {
        return false;
    }
    assert_eq!(socket.conn.alpn_protocol(), Some(b"h2".as_slice()));
    drop(socket);
    let Ok(mut socket) = node.connect(host, false) else {
        return false;
    };
    if write!(
        socket,
        "GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .is_err()
    {
        return false;
    }
    let response = read_response(&mut socket);
    response.status == 200 && response.body == app.body
}

struct Topology<'a> {
    root: &'a Path,
    dns: &'a str,
    admin: u16,
    a: &'a Origin,
    b: &'a Origin,
}

impl Topology<'_> {
    fn config(&self, name: &str, node: &Node, app: &Origin) -> String {
        let root = self.root.display();
        let a = self.a;
        let b = self.b;
        let dns = self.dns;
        let http = node.port;
        let tls = node.tls;
        let mut text = if name == "nginx" {
            // NGINX needs at least eight pages, even on 16 KiB page hosts.
            let zone = 65536.max(8 * rustix::param::page_size());
            format!(
                r#"worker_processes 1;
pid {root}/nginx.pid;
error_log {root}/errors.log;
events {{ worker_connections 4096; }}
http {{
    access_log off;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header Connection "";
    proxy_set_header TE $http_te;
    proxy_pass_trailers on;
    upstream rotating {{
        zone rotating {zone};
        resolver {dns} valid=1s ipv6=off;
        server origin.test:{} resolve;
    }}
    upstream pair {{
        server 127.0.0.1:{};
        server 127.0.0.1:{};
    }}
    server {{
        listen 127.0.0.1:{http};
        server_name pool.test;
        add_header X-Pool-Worker $pid;
        location / {{ proxy_pass http://pair; }}
    }}
    server {{
        listen 127.0.0.1:{http};
        server_name dns.test;
        location / {{ proxy_buffering off; proxy_pass http://rotating; }}
    }}
"#,
                a.port, a.port, b.port
            )
        } else {
            assert_eq!(name, "caddy");
            format!(
                r#"{{
    admin 127.0.0.1:{}
    auto_https off
    default_bind 127.0.0.1
    servers {{
        protocols h1 h2
    }}
}}
http://pool.test:{http} {{
    reverse_proxy {} {} {{
        lb_policy round_robin
    }}
}}
http://dns.test:{http} {{
    reverse_proxy {{
        flush_interval -1
        dynamic a origin.test {} {{
            refresh 1s
            resolvers {dns}
            versions ipv4
        }}
    }}
}}
"#,
                self.admin, a.url, b.url, a.port
            )
        };
        for (host, upstream) in [("a.test", &app.url), ("b.test", &b.url)] {
            if name == "nginx" {
                writeln!(
                    text,
                    r#"    server {{
        listen 127.0.0.1:{tls} ssl;
        http2 on;
        server_name {host};
        ssl_certificate {root}/{host}/chain.pem;
        ssl_certificate_key {root}/{host}/key.pem;
        location / {{ proxy_pass {upstream}; }}
    }}"#
                )
                .unwrap();
            } else {
                writeln!(
                    text,
                    r#"https://{host}:{tls} {{
    tls {root}/{host}/chain.pem {root}/{host}/key.pem
    reverse_proxy {upstream}
}}"#
                )
                .unwrap();
            }
        }
        if name == "nginx" {
            text.push_str("}\n");
        }
        text
    }
}

fn exercise(target: &Target, ca: &Ca, a: &Origin, b: &Origin, c: &Origin, replacement: &Origin) {
    let root = tempdir().unwrap();
    let dns = Dns::new();
    let address = format!("127.0.0.1:{}", dns.port);
    let mut node = Node::new(root.path(), "state", &["--dns", &address], Some(ca));
    let topology = Topology {
        root: root.path(),
        dns: &address,
        admin: port(),
        a,
        b,
    };
    let name = target.name;
    let local = name == "vibegress";
    let provided = if local {
        node.start();
        node.apply(&node.plan("b.test", &b.url, &["--https", "provided"]));
        node.apply(&node.plan(
            "pool.test",
            &a.url,
            &["--upstream", &b.url, "--https", "local"],
        ));
        node.apply(&node.plan(
            "dns.test",
            &format!("http://origin.test:{}", a.port),
            &["--https", "local"],
        ));
        node.state.join("provided")
    } else {
        root.path().to_owned()
    };
    let provide = |host: &str| credentials(&provided.join(host), host, ca, false).2;
    let first = provide("a.test");
    let other = provide("b.test");
    let mut reference = if local {
        node.apply(&node.plan("a.test", &a.url, &["--https", "provided"]));
        None
    } else {
        Some(Reference::start(
            target,
            root.path(),
            topology.admin,
            &topology.config(name, &node, a),
        ))
    };
    wait(12, || {
        if let Some(r) = &mut reference {
            r.check();
        }
        observed(&node, "a.test", &first, a)
    });
    wait(12, || observed(&node, "b.test", &other, b));
    let base = local.then(|| {
        node.cli(&["status"])["revision"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    let trailer = multiplex(node.connect("a.test", true).unwrap(), a);
    assert!(trailer, "{name} lost the negotiated X-End trailer");
    let mut times: Vec<_> = (0..50)
        .map(|_| {
            let start = Instant::now();
            let socket = node.connect("a.test", true).unwrap();
            let ms = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(socket.conn.alpn_protocol(), Some(b"h2".as_slice()));
            ms
        })
        .collect();
    let rotated = provide("a.test");
    assert_ne!(first, rotated);
    if let Some(server) = &mut reference {
        server.reload(&topology.config(name, &node, c), true);
    } else {
        node.apply(&node.plan("a.test", &c.url, &["--https", "provided"]));
    }
    wait(12, || observed(&node, "a.test", &rotated, c));
    assert!(observed(&node, "b.test", &other, b));
    if let Some(server) = &mut reference {
        server.reload(&topology.config(name, &node, a), true);
    } else {
        let plan = node.cli(&["plan", "--rollback-to", &base.unwrap()]);
        node.apply(plan["plan_id"].as_str().unwrap());
    }
    wait(12, || observed(&node, "a.test", &rotated, a));
    assert!(observed(&node, "b.test", &other, b));
    // Keep the rotation probes live throughout reload. Measure the separate
    // round-robin policy only after the final worker has taken over.
    let worker = reference.as_mut().and_then(Reference::wait_for_pool_worker);
    let hits: Vec<_> = (0..40)
        .map(|_| {
            let response = node.get("pool.test", "/");
            assert_eq!(response.status, 200);
            if let Some(pid) = &worker {
                assert_eq!(response.header("x-pool-worker"), Some(pid.as_str()));
            }
            response.body
        })
        .collect();
    for app in [a, b] {
        assert_eq!(hits.iter().filter(|body| **body == app.body).count(), 20);
    }
    wait(12, || node.get("dns.test", "/").body == a.body);
    during_stream(node.port, "dns.test", a, || {
        let start = Instant::now();
        dns.set(Some("127.0.0.2"));
        wait(12, || node.get("dns.test", "/").body == replacement.body);
        println!(
            "{name} pool 20/20, stream across DNS change {:?}",
            start.elapsed()
        );
    });
    for _ in 0..5 {
        assert_eq!(node.get("dns.test", "/").body, replacement.body);
    }
    println!(
        "{name} H2, H1, rotation, isolation and rollback PASS, trailer {trailer}, fresh TCP + context + TLS ms {:?}",
        percentiles(&mut times)
    );
    if local {
        node.stop();
    }
}

#[test]
#[ignore = "requires Linux loopback aliases and pinned NGINX and Caddy"]
fn compare_tls() {
    assert_eq!(
        std::env::consts::OS,
        "linux",
        "requires Linux loopback aliases"
    );
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    let a = Origin::new(&"A".repeat(1024));
    let b = Origin::new("B");
    let c = Origin::new("C");
    let replacement = Origin::bind("new address", "127.0.0.2", a.port);
    for target in comparisons() {
        exercise(&target, &ca, &a, &b, &c, &replacement);
    }
    assert!(ca.lock().attempts.is_empty());
}
