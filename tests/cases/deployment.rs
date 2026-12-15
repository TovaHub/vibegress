//! Opt-in tests for disposable environments. Local replication runs in nodes.rs.
use super::nodes::{Running, issuer_node, private_dir, sync, transfer};
use crate::support::*;
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an empty systemd test guest and VIBEGRESS_TEST_SYSTEMD=1"]
fn service() {
    fn invoke(args: &[&str], root: bool) -> std::process::Output {
        let mut command = Command::new("sudo");
        command.arg("-n");
        if !root {
            command.args(["-u", "vibegress"]);
        }
        output(
            command
                .args([
                    "/usr/local/bin/vibegress",
                    "--state",
                    "/var/lib/vibegress",
                    "--json",
                ])
                .args(args),
            20,
        )
    }

    fn cli(args: &[&str]) -> Value {
        let result = invoke(args, false);
        assert!(result.status.success(), "service CLI failed: {}", args[0]);
        serde_json::from_slice(&result.stdout).unwrap()
    }

    fn ready() -> Value {
        wait(20, || invoke(&["status"], false).status.success());
        cli(&["status"])
    }

    assert_eq!(env::var("VIBEGRESS_TEST_SYSTEMD").as_deref(), Ok("1"));
    let start = ready();
    assert_eq!(start["sites"], json!([]));
    assert_eq!(start["restart_settings"]["http"], "127.0.0.1:8080");
    let host = "unit.test";
    let app = Origin::new("unit");
    let review = cli(&[
        "plan",
        "--host",
        host,
        "--upstream",
        &app.url,
        "--https",
        "local",
    ]);
    assert_eq!(review["before"], json!([]));
    assert_eq!(review["after"][0]["host"], host);
    let apply = ["apply", "--plan", review["plan_id"].as_str().unwrap()];
    let forbidden = invoke(&apply, true);
    assert_eq!(forbidden.status.code(), Some(4));
    assert_eq!(
        serde_json::from_slice::<Value>(&forbidden.stdout).unwrap()["code"],
        "forbidden"
    );
    assert_eq!(request(8080, host, "/").status, 404);
    let active = cli(&apply);
    let check = || {
        let response = request(8080, host, "/");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"unit");
    };
    check();
    assert!(
        output(
            Command::new("sudo").args(["-n", "systemctl", "restart", "vibegress"]),
            40
        )
        .status
        .success()
    );
    let current = ready();
    assert_ne!(current["instance"], start["instance"]);
    assert_eq!(current["revision"], active["revision"]);
    assert_eq!(cli(&apply)["replayed"], true);
    check();
    let revert = cli(&["plan", "--rollback-to", start["revision"].as_str().unwrap()]);
    assert_eq!(revert["before"], review["after"]);
    assert_eq!(revert["after"], json!([]));
    cli(&["apply", "--plan", revert["plan_id"].as_str().unwrap()]);
    assert_eq!(request(8080, host, "/").status, 404);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a disposable Linux guest with SSHFS, FUSE and openssh-sftp-server"]
fn mount() {
    use super::nodes::{pair, stalled_sync};
    use rustix::{
        fs::{StatVfsMountFlags, statvfs},
        process::{Pid, Signal, kill_process},
    };
    use std::os::{
        fd::OwnedFd,
        unix::{fs::MetadataExt, net::UnixStream},
    };

    // The SFTP protocol stays inside a private socket pair, even during a stall.
    struct Mount<'a> {
        sftp: Running,
        _sshfs: Running,
        target: &'a Path,
    }

    impl Drop for Mount<'_> {
        fn drop(&mut self) {
            let _ = kill_process(Pid::from_child(&self.sftp.0), Signal::CONT);
            let result = Command::new("fusermount3")
                .arg("-uz")
                .arg(self.target)
                .status();
            if !std::thread::panicking() {
                assert!(result.unwrap().success());
            }
        }
    }

    let dir = tempdir().unwrap();
    let root = dir.path();
    let host = "mounted.test";
    let app = Origin::new("app");
    let ca = Ca::new(root);
    let (issuer, mut follower, policy) = pair(root, &ca, "mounted/1", host, &app, &app);
    let source = root.join("source");
    let target = root.join("readonly");
    private_dir(&source);
    private_dir(&target);
    let (left, right) = UnixStream::pair().unwrap();
    let sftp = Running(
        Command::new("/usr/lib/openssh/sftp-server")
            .arg("-R")
            .stdin(OwnedFd::from(left.try_clone().unwrap()))
            .stdout(OwnedFd::from(left))
            .spawn()
            .unwrap(),
    );
    let sshfs = Running(
        Command::new("sshfs")
            .args([
                "-f",
                "-o",
                "passive,ro,dir_cache=no,attr_timeout=0,entry_timeout=0",
            ])
            .arg(format!("localhost:{}", source.display()))
            .arg(&target)
            .stdin(OwnedFd::from(right.try_clone().unwrap()))
            .stdout(OwnedFd::from(right))
            .spawn()
            .unwrap(),
    );
    let mounted = Mount {
        sftp,
        _sshfs: sshfs,
        target: &target,
    };
    let base_dev = source.metadata().unwrap().dev();
    wait(12, || target.metadata().is_ok_and(|m| m.dev() != base_dev));
    assert!(
        statvfs(&target)
            .unwrap()
            .f_flag
            .contains(StatVfsMountFlags::RDONLY)
    );
    for node in [&issuer, &follower] {
        transfer(&mut sync(&issuer, &policy, &source, false));
        transfer(&mut sync(&follower, &policy, &target, true));
        node.ready(host);
    }
    assert_eq!(follower.https(host, "/").body, b"app");
    signal(&mounted.sftp.0, Signal::STOP);
    let mut stalled = stalled_sync(&follower, &policy, &target);
    follower.apply(&follower.plan("second.test", &app.url, &["--https", "local"]));
    assert_eq!(follower.get("second.test", "/").body, b"app");
    assert_eq!(follower.https(host, "/").body, b"app");
    follower.stop();
    assert!(stalled.0.try_wait().unwrap().is_none());
    signal(&mounted.sftp.0, Signal::CONT);
    assert!(finish(&mut stalled.0, 5).success());
    follower.start();
    assert_eq!(follower.https(host, "/").body, b"app");
    assert_eq!(follower.get("second.test", "/").body, b"app");
}

struct Remote {
    host: String,
    control: PathBuf,
    base: String,
}

impl Remote {
    fn ssh(&self) -> Command {
        let mut ssh = Command::new("ssh");
        if let Some(config) = env::var_os("VIBEGRESS_TEST_SSH_CONFIG") {
            ssh.arg("-F").arg(config);
        }
        ssh.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-S",
        ])
        .arg(&self.control);
        ssh
    }

    fn command(&self, script: &str) -> Command {
        let mut ssh = self.ssh();
        ssh.arg(&self.host);
        if env::var("VIBEGRESS_TEST_SSH_SUDO").as_deref() == Ok("1") {
            // SSH passes the command through the login shell. Keep stdin for uploads.
            ssh.arg(format!("sudo -n sh -c '{}'", script.replace('\'', "'\\''")));
        } else {
            ssh.arg(script);
        }
        ssh.stdin(Stdio::null());
        ssh
    }

    fn run(&self, script: &str, upload: Option<&Path>) -> String {
        let mut ssh = self.command(&format!("cd {} || exit 1; {script}", self.base));
        if let Some(file) = upload {
            ssh.stdin(fs::File::open(file).unwrap());
        }
        let result = output(&mut ssh, 100);
        assert!(
            result.status.success(),
            "SSH operation failed: {}",
            result.status
        );
        String::from_utf8(result.stdout).unwrap()
    }

    fn cli(&self, args: &str) -> Value {
        let reply = self.run(&format!("{} {args} --json", self.follower()), None);
        let result: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(result["code"], "ok");
        result
    }

    fn follower(&self) -> String {
        format!(
            "setpriv --reuid=nobody --regid=nogroup --clear-groups --no-new-privs ./vg --state {}/data",
            self.base
        )
    }

    fn replicate(&self, issuer: &Node, policy: &str, share: &Path) {
        transfer(&mut sync(issuer, policy, share, false));
        let head = format!("{policy}.head");
        let manifest: Value =
            serde_json::from_slice(&fs::read(share.join(&head)).unwrap()).unwrap();
        let content = hex(&manifest["digest"], 64);
        // Stage immutable content before the manifest. Only the sync namespace sees the share.
        for name in [content, &head] {
            self.run(&format!(
                "umask 077; cat > private/tmp && chown nobody:nogroup private/tmp && mv private/tmp private/share/{name}"
            ), Some(&share.join(name)));
        }
        self.run(&format!(
            "unshare --mount --propagation private sh -ec 'mount --bind private/share view; mount -o remount,bind,ro view; {} sync --import --remote {}/view --policy {policy}'",
            self.follower(), self.base
        ), None);
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        if self.base.is_empty() {
            return;
        }
        // The base was validated before assignment. Check process identity before signaling.
        let clean = format!(
            r#"cd {base} || exit 1
if [ -f pid ]; then
    pid=$(cat pid)
    if [ "$(readlink /proc/$pid/exe)" = {base}/vg ]; then kill -TERM "$pid"; fi
fi
cd / && rm -rf -- {base}"#,
            base = self.base
        );
        let result = self.command(&clean).status();
        if !std::thread::panicking() {
            assert!(
                result.unwrap().success(),
                "could not clean the remote test directory"
            );
        }
    }
}

// Validate each unquoted value crossing into the remote shell.
fn hex(value: &Value, size: usize) -> &str {
    let text = value.as_str().unwrap();
    assert_eq!(text.len(), size);
    assert!(text.bytes().all(|b| b.is_ascii_hexdigit()));
    text
}

#[test]
#[ignore = "requires VIBEGRESS_TEST_SSH and VIBEGRESS_TEST_REMOTE_BINARY for a disposable Linux host"]
fn two_hosts() {
    let host = env::var("VIBEGRESS_TEST_SSH").unwrap();
    assert!(!host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace));
    let linux_binary = PathBuf::from(env::var_os("VIBEGRESS_TEST_REMOTE_BINARY").unwrap());
    assert!(linux_binary.is_file());
    let dir = tempdir().unwrap();
    let root = dir.path();
    let a = Origin::new("issuer");
    let b = Origin::new("follower");
    let ca = Ca::new(root);
    let name = "two.test";
    let (http, tls, upstream) = (port(), port(), port());
    let target = Remote {
        host,
        control: root.join("control"),
        base: String::new(),
    };
    let _tunnel = Running(
        target
            .ssh()
            .args(["-M", "-N"])
            .args(["-L", &format!("127.0.0.1:{http}:127.0.0.1:{http}")])
            .args(["-L", &format!("127.0.0.1:{tls}:127.0.0.1:{tls}")])
            .args(["-R", &format!("127.0.0.1:{upstream}:127.0.0.1:{}", b.port)])
            .arg(&target.host)
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // Keep the master connection alive until the remote cleanup has finished.
    let mut remote = target;
    wait(12, || remote.control.exists());
    let result = output(
        &mut remote.command("umask 077; mktemp -d /tmp/vg-check.XXXXXXXX"),
        20,
    );
    assert!(result.status.success());
    let base = std::str::from_utf8(&result.stdout).unwrap().trim();
    let suffix = base.strip_prefix("/tmp/vg-check.").unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(suffix.bytes().all(|b| b.is_ascii_alphanumeric()));
    remote.base = base.to_owned();
    remote.run(
        "mkdir private private/share view data && chmod 711 . && chmod 700 private && chown nobody:nogroup data private/share && chmod 700 private/share data", None);
    remote.run("cat > vg && chmod 755 vg", Some(&linux_binary));
    let uploaded = remote.run("sha256sum vg", None);
    assert_eq!(
        uploaded.split_whitespace().next().unwrap(),
        digest(fs::read(linux_binary).unwrap())
    );
    remote.run("cat > ca.pem && chmod 444 ca.pem", Some(&ca.root));
    remote.run(&format!(
        "( {} serve --http 127.0.0.1:{http} --https 127.0.0.1:{tls} --role follower --deployment two/1 --ca {}/ca.pem --directory {}/directory >service.log 2>&1 </dev/null & echo $! > pid )",
        remote.follower(), remote.base, ca.url
    ), None);
    wait(12, || {
        remote
            .run("test -S data/admin.sock && echo ready || true", None)
            .trim()
            == "ready"
    });
    let review = remote.cli(&format!(
        "plan --host {name} --upstream http://127.0.0.1:{upstream}"
    ));
    remote.cli(&format!("apply --plan {}", hex(&review["plan_id"], 32)));
    ca.add_endpoint(http);
    let mut issuer = issuer_node(root, &ca, "two/1");
    issuer.apply(&issuer.plan(name, &a.url, &[]));
    let cert = issuer.cert(name);
    let policy = hex(&cert["policy"], 64);
    assert_eq!(
        remote.cli("status")["sites"][0]["certificate"]["policy"],
        policy
    );
    let share = root.join("share");
    private_dir(&share);
    wait(12, || {
        issuer.cert(name)["generation"].as_u64().unwrap() >= 2
    });
    assert_eq!(ca.lock().validations, 0);
    remote.replicate(&issuer, policy, &share);
    wait(25, || issuer.cert(name)["state"] == "ready");
    remote.replicate(&issuer, policy, &share);
    wait(12, || {
        remote.cli("status")["sites"][0]["certificate"]["state"] == "ready"
    });
    assert_eq!(
        remote.cli("status")["sites"][0]["certificate"]["fingerprint"],
        issuer.cert(name)["fingerprint"]
    );
    assert_eq!(issuer.https(name, "/").body, b"issuer");
    issuer.stop();
    let mut socket = tls_connect(tls, name, &ca.root, false).unwrap();
    write!(
        socket,
        "GET / HTTP/1.1\r\nHost: {name}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    socket.flush().unwrap();
    let response = read_response(&mut socket);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"follower");
    let state = ca.lock();
    assert_eq!(state.validations, 1);
    assert_eq!(state.finals.len(), 1);
    assert_eq!(state.orders.len(), 1);
    drop(state);
    assert!(remote.run("find data -name 'account-*'", None).is_empty());
}
