//! Start the built service on loopback and drive the operator CLI with private state.
use super::{
    Ca, Response, Tls, Value, digest, json, port, read_response, request, tls_connect, wait,
};
use rustix::process::{Pid, Signal, kill_process};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn binary() -> PathBuf {
    env::var_os("VIBEGRESS_TEST_BINARY")
        .or_else(|| env::var_os("VIBEGRESS_BIN"))
        .map(PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_vibegress").into())
        .canonicalize()
        .expect("Vibegress test executable")
}

pub fn signal(child: &Child, sig: Signal) {
    let pid = Pid::from_raw(child.id().try_into().unwrap()).unwrap();
    kill_process(pid, sig).unwrap();
}

pub fn finish(child: &mut Child, seconds: u64) -> ExitStatus {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child {} exceeded {seconds}s", child.id());
        }
        thread::sleep(Duration::from_millis(4));
    }
}

pub fn output(cmd: &mut Command, seconds: u64) -> Output {
    // Drain both pipes while the child runs. A full status document can exceed pipe capacity.
    fn drain(mut reader: impl Read) -> Vec<u8> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data).unwrap();
        data
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start command");
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    thread::scope(|s| {
        let out = s.spawn(move || drain(stdout));
        let err = s.spawn(move || drain(stderr));
        let status = finish(&mut child, seconds);
        Output {
            status,
            stdout: out.join().unwrap(),
            stderr: err.join().unwrap(),
        }
    })
}

pub struct Node {
    pub state: PathBuf,
    pub log: PathBuf,
    pub port: u16,
    pub tls: u16,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub child: Option<Child>,
    pub slow_sink: bool,
    pub ca: Option<PathBuf>,
}

impl Node {
    pub fn new(root: &Path, state: &str, args: &[&str], ca: Option<&Ca>) -> Self {
        let http = port();
        let tls = port();
        let mut options = vec!["serve".into(), "--http".into(), format!("127.0.0.1:{http}")];
        options.extend(args.iter().map(|s| s.to_string()));
        if let Some(ca) = ca {
            options.extend([
                "--https".into(),
                format!("127.0.0.1:{tls}"),
                "--ca".into(),
                ca.root.display().to_string(),
                "--directory".into(),
                format!("{}/directory", ca.url),
                "--accept-terms".into(),
            ]);
            ca.add_endpoint(http);
        }
        Self {
            state: root.join(state),
            log: root.join(format!("{state}.log")),
            port: http,
            tls,
            args: options,
            env: BTreeMap::new(),
            child: None,
            slow_sink: false,
            ca: ca.map(|c| c.root.clone()),
        }
    }
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(binary());
        c.arg("--state").arg(&self.state);
        c
    }
    pub fn start(&mut self) {
        assert!(self.child.is_none(), "service already started");
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .unwrap();
        let err = if self.slow_sink {
            Stdio::piped()
        } else {
            Stdio::from(log.try_clone().unwrap())
        };
        self.child = Some(
            self.cmd()
                .args(&self.args)
                .envs(&self.env)
                .stdout(log)
                .stderr(err)
                .spawn()
                .expect("start service"),
        );
        wait(12, || {
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                panic!(
                    "service startup failed ({status}): {}",
                    fs::read_to_string(&self.log).unwrap()
                );
            }
            self.state.join("admin.sock").exists() && self.run(&["status"])["code"] == "ok"
        });
    }
    pub fn terminate(&self) {
        signal(self.child.as_ref().expect("running service"), Signal::TERM);
    }
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if child.try_wait().unwrap().is_none() {
                signal(&child, Signal::TERM);
            }
            assert!(
                finish(&mut child, 15).success(),
                "service shutdown failed, see {:?}",
                self.log
            );
        }
    }
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    pub fn run(&self, args: &[&str]) -> Value {
        let result = output(self.cmd().args(args).arg("--json"), 18);
        let reply: Value = serde_json::from_slice(&result.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid CLI response to {args:?}: {e} ({})",
                String::from_utf8_lossy(&result.stderr)
            )
        });
        assert_eq!(
            result.status.success(),
            reply["code"] == "ok",
            "{args:?}: {reply}"
        );
        reply
    }
    pub fn expect(&self, args: &[&str], code: &str) -> Value {
        let reply = self.run(args);
        assert_eq!(reply["code"], code, "{args:?}: {reply}");
        reply
    }
    pub fn cli(&self, args: &[&str]) -> Value {
        self.expect(args, "ok")
    }
    pub fn plan(&self, host: &str, url: &str, extra: &[&str]) -> String {
        let mut args = vec!["plan", "--host", host, "--upstream", url];
        args.extend_from_slice(extra);
        self.cli(&args)["plan_id"].as_str().unwrap().to_owned()
    }
    pub fn apply(&self, plan: &str) -> Value {
        self.cli(&["apply", "--plan", plan])
    }
    pub fn load(&self, sites: Value) -> Value {
        let file = tempfile::NamedTempFile::new_in(self.state.parent().unwrap()).unwrap();
        serde_json::to_writer(file.as_file(), &json!({"schema_version":1,"sites":sites})).unwrap();
        let review = self.cli(&["plan", "--file", file.path().to_str().unwrap()]);
        self.apply(review["plan_id"].as_str().unwrap())
    }
    pub fn cert(&self, host: &str) -> Value {
        self.cli(&["status", "--host", host])["sites"][0]["certificate"].take()
    }
    pub fn ready(&self, host: &str) -> String {
        wait(20, || {
            let cert = self.cert(host);
            assert!(cert["error"].is_null(), "{host}: {cert}");
            cert["state"] == "ready"
        });
        let stream = self.connect(host, false).unwrap();
        digest(&stream.conn.peer_certificates().unwrap()[0])
    }
    pub fn get(&self, host: &str, path: &str) -> Response {
        request(self.port, host, path)
    }
    pub fn connect(&self, host: &str, h2: bool) -> io::Result<Tls> {
        tls_connect(self.tls, host, self.ca.as_deref().unwrap(), h2)
    }
    pub fn https(&self, host: &str, path: &str) -> Response {
        let mut conn = self.connect(host, false).unwrap();
        write!(
            conn,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        read_response(&mut conn)
    }
}
impl Drop for Node {
    fn drop(&mut self) {
        if thread::panicking() {
            self.kill();
        } else {
            self.stop();
        }
    }
}
