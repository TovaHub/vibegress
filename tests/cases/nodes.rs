//! Exercise the same sync executable with delayed, missing and stale spools.
use crate::support::*;
use std::{
    fs::{self, File, TryLockError},
    os::unix::fs::DirBuilderExt,
    path::Path,
    process::{Child, Command},
};

pub(super) fn private_dir(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

pub(super) fn issuer_node(root: &Path, ca: &Ca, deployment: &str) -> Node {
    let mut issuer = Node::new(
        root,
        "issuer",
        &["--role", "issuer", "--deployment", deployment],
        Some(ca),
    );
    for port in &ca.lock().endpoints {
        issuer
            .args
            .extend(["--endpoint".to_owned(), format!("127.0.0.1:{port}")]);
    }
    issuer.start();
    issuer
}

pub(super) fn pair(
    root: &Path,
    ca: &Ca,
    deployment: &str,
    host: &str,
    primary: &Origin,
    secondary: &Origin,
) -> (Node, Node, String) {
    let mut follower = Node::new(
        root,
        "follower",
        &["--role", "follower", "--deployment", deployment],
        Some(ca),
    );
    follower.start();
    let issuer = issuer_node(root, ca, deployment);
    follower.apply(&follower.plan(host, &secondary.url, &[]));
    issuer.apply(&issuer.plan(host, &primary.url, &[]));
    let policy = issuer.cert(host)["policy"].as_str().unwrap().to_owned();
    assert_eq!(follower.cert(host)["policy"], policy);
    wait(12, || generation(&issuer, host) >= 2);
    assert_eq!(ca.lock().validations, 0);
    (issuer, follower, policy)
}

fn generation(node: &Node, host: &str) -> u64 {
    node.cert(host)["generation"].as_u64().unwrap()
}

pub(super) fn sync(node: &Node, policy: &str, remote: &Path, import: bool) -> Command {
    let mut command = node.cmd();
    command
        .args(["sync", "--policy", policy, "--remote"])
        .arg(remote);
    if import {
        command.arg("--import");
    }
    command
}

pub(super) fn transfer(command: &mut Command) {
    let result = output(command, 5);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn delete(node: &Node, host: &str) {
    let plan = node.cli(&["plan", "--host", host, "--delete"]);
    node.apply(plan["plan_id"].as_str().unwrap());
}

#[test]
fn test_nodes() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let ca = Ca::new(root);
    let a = Origin::new("original");
    let b = Origin::new("other");
    let host = "shared.test";
    let (mut issuer, mut follower, policy) = pair(root, &ca, "sample/1", host, &a, &b);
    let share = root.join("share");
    private_dir(&share);
    let mut export = sync(&issuer, &policy, &share, false);
    let mut import = sync(&follower, &policy, &share, true);
    let mut replicate = || {
        transfer(&mut export);
        transfer(&mut import);
    };

    // Preserve the challenge transfer for a stale replay after the bundle arrives.
    replicate();
    let early = root.join("early");
    copy_tree(&share, &early);
    let original = issuer.ready(host);
    assert_eq!(follower.get(host, "/").status, 503);
    replicate();
    assert_eq!(follower.ready(host), original);
    assert!(!fs::read_dir(&follower.state).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("account-")
    }));
    assert_eq!(ca.lock().orders.len(), 1);
    issuer.stop();
    assert_eq!(follower.https(host, "/").body, b"other");
    follower.stop();
    let replay = output(&mut sync(&follower, &policy, &early, true), 5);
    assert!(!replay.status.success());
    assert!(String::from_utf8_lossy(&replay.stderr).contains("generation rollback"));
    follower.start();
    assert_eq!(follower.https(host, "/").body, b"other");
    assert_eq!(follower.ready(host), original);

    // Recover only after fencing the old issuer.
    let backup = root.join("issuer-backup");
    copy_tree(&issuer.state, &backup);
    fs::remove_dir_all(&issuer.state).unwrap();
    copy_tree(&backup, &issuer.state);
    issuer.start();
    assert_eq!(issuer.ready(host), original);
    assert_eq!(ca.lock().orders.len(), 1);
    let before = generation(&issuer, host);
    issuer.cli(&["block", "--host", host, "--fingerprint", &original]);
    wait(12, || ca.lock().orders.len() == 2);
    wait(12, || generation(&issuer, host) >= before + 2);
    replicate();
    wait(12, || follower.get(host, "/").status == 503);
    assert!(follower.connect(host, false).is_err());
    let replacement = issuer.ready(host);
    assert_ne!(replacement, original);
    replicate();
    assert_eq!(follower.ready(host), replacement);
    delete(&issuer, host);
    replicate();
    wait(12, || follower.get(host, "/").status == 503);
    follower.stop();
    follower.start();
    assert_eq!(follower.get(host, "/").status, 503);
    assert_eq!(ca.lock().orders.len(), 2);
}

// Keep the stalled process alive through the serving process's shutdown.
pub(super) struct Running(pub Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn stalled_sync(node: &Node, policy: &str, remote: &Path) -> Running {
    let mut import = sync(node, policy, remote, true);
    let child = Running(import.spawn().unwrap());
    let lock = node.state.join("inbox").join(format!("{policy}.lock"));
    wait(12, || {
        File::open(&lock).is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
    });
    let duplicate = output(&mut import, 3);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("state already in use"));
    child
}

#[test]
fn test_fenced_transfer_and_reassignment() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let ca = Ca::new(root);
    let a = Origin::new("original");
    let b = Origin::new("other");
    let c = Origin::new("new");
    let host = "assigned.test";
    let mut follower = Node::new(
        root,
        "state",
        &["--role", "follower", "--deployment", "sample/2"],
        Some(&ca),
    );
    follower.start();
    follower.apply(&follower.plan(host, &a.url, &[]));
    let policy = follower.cert(host)["policy"].as_str().unwrap().to_owned();
    let remote = root.join("delayed");
    private_dir(&remote);
    let fifo = remote.join(format!("{policy}.head"));
    assert!(
        output(Command::new("mkfifo").args(["-m", "600"]).arg(fifo), 3)
            .status
            .success()
    );

    let mut stalled = stalled_sync(&follower, &policy, &remote);
    follower.apply(&follower.plan("different.test", &b.url, &["--https", "local"]));
    assert_eq!(follower.get("different.test", "/").body, b"other");
    delete(&follower, host);
    follower.apply(&follower.plan(host, &c.url, &[]));
    assert!(
        follower.cert(host)["error"]
            .as_str()
            .unwrap()
            .contains("epoch")
    );
    follower.stop();
    assert!(stalled.0.try_wait().unwrap().is_none());
}
