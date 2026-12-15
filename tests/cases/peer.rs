//! The socket peer must survive trusted forwarding and reader publication.
use crate::support::*;
use std::io::Write;

#[test]
fn peer_and_request_fields() {
    let root = tempdir().unwrap();
    let app = Origin::new("peer");
    let host = "peer.test";
    let mut node = Node::new(root.path(), "state", &["--trust", "127.0.0.1/32"], None);
    node.start();
    let plan = node.plan(
        host,
        &app.url,
        &[
            "--https",
            "local",
            "--request-field",
            "peer-ip=X-Peer-IP",
            "--request-field",
            "peer-port=X-Peer-Port",
            "--request-field",
            "header:Via=X-Via",
            "--request-field",
            "header:X-Unset=X-Missing",
        ],
    );
    node.apply(&plan);
    for bad in [
        "peer-ip=Host",
        "peer-ip=X-Real-IP",
        "header:Authorization=X-Auth",
        "header:Cookie=X-Auth",
        "peer-ip=X-Forwarded-For",
        "header:X-Loop=X-Loop",
        "peer-port=X-Bad Name",
        "unknown=X-Foo",
    ] {
        node.expect(
            &["plan", "--host", host, "--request-field", bad],
            "invalid_input",
        );
    }
    for options in [
        [
            "--request-field",
            "peer-port=X-Foo",
            "--request-field",
            "peer-ip=x-foo",
        ],
        [
            "--request-field",
            "peer-ip=X-Foo",
            "--request-field",
            "header:X-Foo=X-Bar",
        ],
        [
            "--cookie-field",
            "request:a=X-Foo",
            "--request-field",
            "peer-ip=x-FOO",
        ],
    ] {
        let mut args = vec!["plan", "--host", host];
        args.extend(options);
        node.expect(&args, "invalid_input");
    }
    let check = |node: &Node| {
        let mut client = tcp(node.port);
        let port = client.local_addr().unwrap().port().to_string();
        client
            .write_all(
                b"GET / HTTP/1.1\r\nHost: peer.test\r\nConnection: close\r\n\
            X-Forwarded-For: 192.0.2.1:123\r\nX-Peer-IP: wrong\r\nX-Peer-Port: 1\r\n\
            Via: first\r\nVia: second\r\nX-Via: wrong\r\nX-Missing: wrong\r\n\r\n",
            )
            .unwrap();
        assert_eq!(read_response(&mut client).status, 200);
        let seen = app.seen();
        let fields = &seen.last().unwrap().1;
        let all = |key: &str| {
            fields
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(all("x-peer-ip"), ["127.0.0.1"]);
        assert_eq!(all("x-peer-port"), [port.as_str()]);
        assert_eq!(all("x-forwarded-for"), ["192.0.2.1"]);
        assert_eq!(all("via"), ["first", "second"]);
        assert_eq!(all("x-via"), ["first, second"]);
        assert!(all("x-missing").is_empty());
    };
    check(&node);
    node.stop();
    node.start();
    check(&node);
    node.apply(&node.plan(host, &app.url, &["--request-field", "off"]));
    assert_eq!(node.get(host, "/").status, 200);
    assert!(
        !app.seen()
            .last()
            .unwrap()
            .1
            .iter()
            .any(|(key, _)| key.starts_with("x-peer-"))
    );
}

#[test]
fn forwarded_address_literals() {
    let root = tempdir().unwrap();
    let app = Origin::new("address");
    let mut node = Node::new(root.path(), "state", &["--trust", "127.0.0.1/32"], None);
    node.start();
    node.apply(&node.plan("ip.test", &app.url, &["--https", "local"]));
    for (input, selected) in [
        ("192.0.2.1:123", "192.0.2.1"),
        ("2001:db8::1", "2001:db8::1"),
        ("[2001:db8::2]:123", "2001:db8::2"),
        ("[2001:db8::3]", "2001:db8::3"),
        ("192.0.2.1, [2001:db8::4], 127.0.0.1", "2001:db8::4"),
        ("[192.0.2.2]", "127.0.0.1"),
        ("[2001:db8::2]:bad", "127.0.0.1"),
        ("[2001:db8::2", "127.0.0.1"),
    ] {
        let data = format!(
            "GET / HTTP/1.1\r\nHost: ip.test\r\nX-Forwarded-For: {input}\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            read_response(&mut wire(node.port, data).as_slice()).status,
            200
        );
        let seen = app.seen();
        let addresses: Vec<_> = seen
            .last()
            .unwrap()
            .1
            .iter()
            .filter(|(key, _)| key == "x-forwarded-for")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(addresses, [selected], "{input}");
    }
}
