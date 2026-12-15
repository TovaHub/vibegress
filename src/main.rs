mod cli;
mod config;
mod control;
mod live;
mod management;
mod proxy;
mod replication;
mod routing;
mod server;
mod store;
mod telemetry;
mod tls;
mod upstream;

use std::process::ExitCode;

fn main() -> ExitCode {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("first provider");
    match cli::run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("vibegress: {e:#}");
            ExitCode::FAILURE
        }
    }
}
