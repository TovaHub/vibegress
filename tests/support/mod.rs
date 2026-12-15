//! Test fixtures live outside the service and use only its public process interfaces.
mod ca;
mod client;
mod dns;
mod h2client;
mod node;
mod origin;
pub(crate) mod replay;
mod servers;

pub use ca::Ca;
pub use client::*;
pub use dns::Dns;
pub use h2client::H2;
pub use node::*;
pub use origin::{Origin, Server, parse_request};
pub use serde_json::{Value, json};
pub use servers::*;
pub use tempfile::TempDir;

use std::{
    fs, io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

pub fn tempdir() -> io::Result<TempDir> {
    // The platform's default temporary directory can exceed the Unix socket path limit.
    tempfile::Builder::new()
        .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .tempdir_in("/tmp")
}

pub fn wait(seconds: u64, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(seconds);
    while !check() {
        assert!(Instant::now() < until, "condition not met in {seconds}s");
        thread::sleep(Duration::from_millis(40));
    }
}

pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    openssl::sha::sha256(bytes.as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    fs::set_permissions(destination, source.metadata().unwrap().permissions()).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &path);
        } else {
            assert!(entry.file_type().unwrap().is_file());
            fs::copy(entry.path(), path).unwrap();
        }
    }
}
