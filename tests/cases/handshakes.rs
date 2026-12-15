//! Separate fresh TLS handshake time from TCP and context setup.
use super::compare::{percentiles, require_procfs, usage};
use crate::support::*;
use openssl::ssl::{Error, Ssl, SslContext, SslMethod, SslStream, SslVerifyMode, SslVersion};
use std::{
    process::{Command, Stdio},
    time::Instant,
};

fn exercise(
    endpoint: u16,
    ca: &Ca,
    count: usize,
    group: Option<&str>,
    version: SslVersion,
) -> Result<(Vec<f64>, Vec<f64>), Error> {
    let mut context = SslContext::builder(SslMethod::tls_client()).unwrap();
    context.set_ca_file(&ca.root).unwrap();
    context.set_verify(SslVerifyMode::PEER);
    context.set_alpn_protos(b"\x02h2").unwrap();
    context.set_min_proto_version(Some(version)).unwrap();
    context.set_max_proto_version(Some(version)).unwrap();
    if let Some(group) = group {
        context.set_groups_list(group).unwrap();
    }
    let context = context.build();
    let mut samples = Vec::with_capacity(count);
    let mut dial = Vec::with_capacity(count);
    for _ in 0..count {
        let before = Instant::now();
        let socket = tcp(endpoint);
        let mut ssl = Ssl::new(&context).unwrap();
        ssl.set_hostname("localhost").unwrap();
        ssl.param_mut().set_host("localhost").unwrap();
        let mut stream = SslStream::new(ssl, socket).unwrap();
        let start = Instant::now();
        stream.connect()?;
        let elapsed = start.elapsed();
        assert!(!stream.ssl().session_reused());
        assert_eq!(
            stream.ssl().selected_alpn_protocol(),
            Some(b"h2".as_slice())
        );
        dial.push((start - before).as_secs_f64() * 1_000.);
        samples.push(elapsed.as_secs_f64() * 1_000.);
    }
    Ok((dial, samples))
}

fn default_group(endpoint: u16, ca: &Ca, version: SslVersion) -> String {
    let flag = if version == SslVersion::TLS1_3 {
        "-tls1_3"
    } else {
        "-tls1_2"
    };
    let result = output(
        Command::new("openssl")
            .args([
                "s_client",
                "-brief",
                "-connect",
                &format!("127.0.0.1:{endpoint}"),
                "-servername",
                "localhost",
                "-verify_hostname",
                "localhost",
                "-verify_return_error",
                "-CAfile",
            ])
            .arg(&ca.root)
            .args(["-alpn", "h2", flag])
            .stdin(Stdio::null()),
        5,
    );
    let log = String::from_utf8(result.stderr).unwrap();
    assert!(result.status.success(), "{log}");
    log.lines()
        .find(|s| s.contains("Temp Key:") || s.starts_with("Negotiated TLS"))
        .unwrap_or_else(|| panic!("{log}"))
        .to_owned()
}

#[test]
#[ignore = "requires Linux procfs and OpenSSL s_client"]
fn handshakes() {
    require_procfs();
    println!("{}", openssl::version::version());
    let root = tempdir().unwrap();
    let ca = Ca::new(root.path());
    for target in binaries() {
        let name = target.name;
        let url = format!("http://127.0.0.1:{}", port());
        let proxy = server(
            &target,
            &[("localhost", &url)],
            Profile {
                client_ca: Some(&ca),
                ..Default::default()
            },
        );
        for (label, version) in [
            ("TLS1.3", SslVersion::TLS1_3),
            ("TLS1.2", SslVersion::TLS1_2),
        ] {
            println!("{name} {label} {}", default_group(proxy.port, &ca, version));
            exercise(proxy.port, &ca, 10, None, version).unwrap();
            // TLS 1.2 also needs the ECDSA certificate's curve enabled.
            let mut groups = vec![None, Some("prime256v1")];
            if version == SslVersion::TLS1_3 {
                groups.extend([Some("X25519"), Some("secp384r1")]);
            }
            for group in groups {
                let before = usage(proxy.pid());
                let (mut dial, mut samples) = match exercise(proxy.port, &ca, 200, group, version) {
                    Ok(data) => data,
                    Err(err) => {
                        // The pinned Caddy build excludes P-384. OpenSSL 3 and
                        // 4 use different names for the same peer TLS alert.
                        const HANDSHAKE_FAILURE: i32 = 1040;
                        let reason = err
                            .ssl_error()
                            .and_then(|s| s.errors().last())
                            .map(|e| e.reason_code());
                        assert!(
                            name == "caddy"
                                && group == Some("secp384r1")
                                && reason == Some(HANDSHAKE_FAILURE),
                            "{name} {label} {group:?}: {err}"
                        );
                        println!("{name} {label} {group:?} rejected {err}");
                        continue;
                    }
                };
                let after = usage(proxy.pid());
                let cost = (after.cpu - before.cpu) * 1000. / samples.len() as f64;
                println!(
                    "{name} {label} {} handshake p50/p95/p99 ms {:?}, connect+wrap p50 ms {:.3}, CPU ms/handshake {:.3}",
                    group.unwrap_or("default"),
                    percentiles(&mut samples),
                    percentiles(&mut dial)[0],
                    cost
                );
            }
        }
    }
    assert!(ca.lock().orders.is_empty());
}
