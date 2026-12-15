//! Interrupt actual record and head writes on a local Linux filesystem.
#![cfg(target_os = "linux")]

use crate::support::*;
use std::{fs, process::Command, thread, time::Duration};

#[derive(Clone, Copy, PartialEq)]
enum Failure {
    BeforeHead(usize),
    Uncertain,
    Killed,
}

fn check_repeated_failure(node: &Node, apply: &[&str], attempts: usize) {
    let pid = node.child.as_ref().unwrap().id();
    let resources =
        || ["fd", "task"].map(|name| fs::read_dir(format!("/proc/{pid}/{name}")).unwrap().count());
    node.expect(apply, "commit_failed");
    if attempts == 1 {
        return;
    }
    let probe = || {
        // Read through EOF before sampling. Receiving the last body byte alone
        // can race the server closing the client descriptor.
        let reply = wire(
            node.port,
            b"GET / HTTP/1.1\r\nHost: stable.test\r\nConnection: close\r\n\r\n",
        );
        let response = read_response(&mut reply.as_slice());
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"app");
    };
    probe();
    let mut baseline = None;
    wait(3, || {
        let sample = resources();
        baseline.replace(sample) == Some(sample)
    });
    let baseline = baseline.unwrap();
    for _ in 1..attempts {
        node.expect(apply, "commit_failed");
    }
    probe();
    let mut matched = false;
    wait(3, || {
        let previous = matched;
        matched = resources() == baseline;
        previous && matched
    });
    for item in fs::read_dir(&node.state).unwrap() {
        let name = item.unwrap().file_name();
        assert!(!name.to_string_lossy().starts_with(".pending-"), "{name:?}");
    }
    assert_eq!(node.cli(&["status"])["metrics"]["active"], 0);
}

fn inject(fault: &str, failure: Failure) {
    eprintln!("Injecting {fault}");
    let root = tempdir().unwrap();
    let mut node = Node::new(root.path(), "state", &[], None);
    let origin = Origin::new("app");
    node.start();
    node.apply(&node.plan("stable.test", &origin.url, &["--https", "local"]));
    let revision = node.cli(&["status"])["revision"].clone();
    node.stop();

    let head = node.state.join("head");
    let original = fs::read(&head).unwrap();
    let trace = root.path().join("trace");
    let server = node.cmd();
    // -D keeps the tracee as our child, so Node owns and reaps the actual server.
    node.child = Some(
        Command::new("strace")
            .args(["-D", "-f", "-qq", "-e", "trace=fsync,renameat,rename", "-e"])
            .arg(format!("inject={fault}"))
            .arg("-o")
            .arg(&trace)
            .arg(server.get_program())
            .args(server.get_args())
            .args(&node.args)
            .stderr(fs::File::create(&node.log).unwrap())
            .spawn()
            .expect("install strace to run persistence fault tests"),
    );
    wait(12, || node.state.join("admin.sock").exists());
    let plan = node.plan("edit.test", &origin.url, &["--https", "local"]);
    let apply = ["apply", "--plan", plan.as_str()];
    match failure {
        Failure::Killed => {
            // The new head is visible, but strace is holding the fsync return.
            let mut cmd = node.cmd();
            cmd.args(apply).arg("--json");
            thread::scope(|scope| {
                let client = scope.spawn(move || output(&mut cmd, 8));
                wait(3, || fs::read(&head).unwrap() != original);
                thread::sleep(Duration::from_millis(200));
                assert!(!client.is_finished());
                assert_eq!(node.get("edit.test", "/").status, 404);
                node.kill();
                let result = client.join().unwrap();
                assert_eq!(result.status.code(), Some(5));
                let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(reply["code"], "outcome_unknown");
            });
        }
        Failure::BeforeHead(attempts) => check_repeated_failure(&node, &apply, attempts),
        Failure::Uncertain => {
            node.expect(&apply, "commit_uncertain");
            assert_eq!(node.cli(&["status"])["writer_ready"], false);
            node.expect(&apply, "commit_uncertain");
        }
    }
    if failure != Failure::Killed {
        assert_eq!(node.get("edit.test", "/").status, 404);
        node.stop();
        assert!(fs::read_to_string(&trace).unwrap().contains("INJECTED"));
    }

    node.start();
    if matches!(failure, Failure::BeforeHead(_)) {
        assert_eq!(node.cli(&["status"])["revision"], revision);
        node.expect(&apply, "unknown_plan");
    } else {
        assert_eq!(node.get("edit.test", "/").body, b"app");
        assert_eq!(node.apply(&plan)["replayed"], true);
    }
    node.stop();
}

#[test]
#[ignore = "requires Linux strace syscall injection and a local filesystem"]
fn durability() {
    inject("fsync:error=EIO:when=1+1", Failure::BeforeHead(100));
    for point in [2, 3] {
        inject(
            &format!("fsync:error=EIO:when={point}"),
            Failure::BeforeHead(1),
        );
    }
    for point in [1, 2] {
        inject(
            &format!("rename,renameat:error=EIO:when={point}"),
            Failure::BeforeHead(1),
        );
    }
    inject("fsync:error=EIO:when=4", Failure::Uncertain);
    inject("fsync:delay_exit=4s:when=4", Failure::Killed);
}
