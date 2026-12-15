//! Exercise a blocked pipe, delayed syscalls and actual stderr write errors.
#![cfg(target_os = "linux")]

use crate::support::*;
use rustix::process::{Pid, Resource, getrlimit, prlimit};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

fn metrics(node: &Node) -> Value {
    node.cli(&["status"])["metrics"].take()
}

fn traced(root: &Path, options: &[&str], sink: Option<&Path>) -> Node {
    let mut node = Node::new(root, "state", &[], None);
    let server = node.cmd();
    // Keep the tracer's diagnostics out of the JSON records. The shell ignores
    // SIGXFSZ so restricting the file size yields a write error in the server.
    let diagnostics = fs::File::create(root.join("tracer.log")).unwrap();
    node.child = Some(
        Command::new("strace")
            .args([
                "-D",
                "-f",
                "-qq",
                "-e",
                "trace=write,writev",
                "--trace-fds=2",
                "-o",
            ])
            .arg(root.join("trace"))
            .args(options)
            .args(["sh", "-c", r#"trap "" XFSZ; exec "$@" 2>"$0""#])
            .arg(sink.unwrap_or(&node.log))
            .arg(server.get_program())
            .args(server.get_args())
            .args(&node.args)
            .stdout(diagnostics.try_clone().unwrap())
            .stderr(diagnostics)
            .spawn()
            .expect("install strace to run access log fault tests"),
    );
    wait(12, || node.state.join("admin.sock").exists());
    assert_eq!(metrics(&node)["completed"], 0);
    node
}

fn burst(node: &Node, count: usize) {
    let mut stream = tcp(node.port);
    for _ in 0..count {
        stream
            .write_all(b"GET /?private_test_value HTTP/1.1\r\nHost: unknown.test\r\n\r\n")
            .unwrap();
        assert_eq!(read_response(&mut stream).status, 404);
    }
}

fn check_records(raw: &str, count: usize) {
    assert!(!raw.contains("private_test_value"));
    let mut rows: Vec<Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        rows.pop().unwrap(),
        json!({"event":"shutdown","forced_tasks":0})
    );
    assert_eq!(rows.len(), count);
    for row in &rows {
        assert_eq!(row["status"], 404);
        assert_eq!(row["outcome"], "complete");
        assert_eq!(row.get("route"), Some(&Value::Null));
    }
}

#[test]
fn test_stalled_writer_resumes() {
    let root = tempdir().unwrap();
    let mut node = Node::new(root.path(), "state", &[], None);
    node.slow_sink = true;
    node.start();
    let count = 1536;
    burst(&node, count);
    let stats = metrics(&node);
    assert!(stats["log_queue"].as_u64().unwrap() > 0);
    assert_eq!(stats["log_drops"], 0);
    let pipe = node.child.as_mut().unwrap().stderr.take().unwrap();
    let drain = thread::spawn(move || io::read_to_string(pipe).unwrap());
    node.stop();
    check_records(&drain.join().unwrap(), count);
}

#[test]
#[ignore = "requires Linux strace write injection"]
fn test_short_write_delay() {
    let root = tempdir().unwrap();
    let mut node = traced(root.path(), &["-e", "inject=write:delay_exit=1ms"], None);
    let count = 2048;
    burst(&node, count);
    let stats = metrics(&node);
    node.stop();
    assert_eq!(stats["completed"], count);
    assert_eq!(stats["log_drops"], 0);
    check_records(&fs::read_to_string(&node.log).unwrap(), count);
    let trace = fs::read_to_string(root.path().join("trace")).unwrap();
    let writes = trace.matches("write(2,").count();
    assert!((1..=count + 1).contains(&writes), "{writes} writes");
}

#[test]
#[ignore = "requires Linux strace and prlimit"]
fn test_recovery_after_write_failure() {
    let root = tempdir().unwrap();
    let mut node = traced(root.path(), &[], None);
    let pid = Pid::from_child(node.child.as_ref().unwrap());
    let mut limit = getrlimit(Resource::Fsize);
    limit.current = Some(0);
    let previous = prlimit(Some(pid), Resource::Fsize, limit).unwrap();
    burst(&node, 1);
    wait(12, || metrics(&node)["log_write_errors"] == 1);
    prlimit(Some(pid), Resource::Fsize, previous).unwrap();
    thread::sleep(Duration::from_millis(1100));
    burst(&node, 32);
    wait(12, || metrics(&node)["log_written"] == 32);
    assert_eq!(metrics(&node)["log_drops"], 1);
    node.stop();
    check_records(&fs::read_to_string(&node.log).unwrap(), 32);
}

#[test]
#[ignore = "requires Linux strace and /dev/full"]
fn test_storage_full() {
    let root = tempdir().unwrap();
    let mut node = traced(root.path(), &[], Some(Path::new("/dev/full")));
    let trace = root.path().join("trace");
    burst(&node, 1);
    wait(12, || {
        fs::read_to_string(&trace).unwrap().contains("ENOSPC")
    });
    burst(&node, 64);
    wait(12, || {
        let stats = metrics(&node);
        stats["log_queue"] == 0 && stats["log_drops"] == 65
    });
    assert_eq!(metrics(&node)["log_write_errors"], 1);
    thread::sleep(Duration::from_millis(1100));
    burst(&node, 1);
    wait(12, || metrics(&node)["log_write_errors"] == 2);
    assert_eq!(metrics(&node)["log_drops"], 66);
    node.stop();
    assert_eq!(
        fs::read_to_string(trace).unwrap().matches("ENOSPC").count(),
        2
    );
}
