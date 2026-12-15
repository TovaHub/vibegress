use crate::{
    config::{Edit, Settings},
    management::{self, Change, Command, Request},
    replication, server, store,
};
use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use std::{path::PathBuf, time::Duration};
use tokio::{net::UnixStream, time::timeout};

#[derive(Parser)]
#[command(
    version,
    about = "Route applications through a locally managed HTTPS proxy"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        env = "VIBEGRESS_STATE",
        default_value = "/var/lib/vibegress"
    )]
    state: PathBuf,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Start listeners and recover the committed head
    Serve(Box<Settings>),
    /// Read committed routes, passive health and TLS readiness
    Status {
        #[arg(long)]
        host: Option<String>,
    },
    /// Review a host edit, complete replacement or historical revision
    #[command(
        override_usage = "vibegress plan [OPTIONS] (--host HOST | --file PATH | --rollback-to REVISION)"
    )]
    Plan(Box<Plan>),
    /// Approve the exact reviewed plan
    Apply {
        #[arg(long)]
        plan: String,
    },
    /// Emergency block of the currently served leaf SHA-256
    Block {
        #[arg(long)]
        host: String,
        #[arg(long)]
        fingerprint: String,
    },
    /// Transfer one approved site's local spool to or from a private mount
    Sync {
        #[arg(long)]
        remote: PathBuf,
        #[arg(long)]
        policy: String,
        #[arg(long)]
        import: bool,
    },
}

#[derive(clap::Args)]
struct Plan {
    #[arg(long, conflicts_with_all = ["host", "rollback_to"])]
    file: Option<PathBuf>,
    #[arg(long, conflicts_with = "host")]
    rollback_to: Option<String>,
    #[command(flatten)]
    edit: Option<Edit>,
}

pub fn run() -> Result<u8> {
    let args = Cli::parse();
    let state = args.state;
    let command = match args.command {
        Action::Serve(settings) => {
            settings.validate()?;
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(server::run(state, *settings))?;
            return Ok(0);
        }
        Action::Sync {
            remote,
            policy,
            import,
        } => {
            replication::sync(&state, &remote, &policy, import)?;
            return Ok(0);
        }
        Action::Status { host } => Command::Status { host },
        Action::Apply { plan } => Command::Apply { plan },
        Action::Block { host, fingerprint } => Command::Block { host, fingerprint },
        Action::Plan(plan) => {
            let change = match (plan.file, plan.rollback_to, plan.edit) {
                (Some(file), None, None) => {
                    let bytes = store::read(&file)?;
                    ensure!(bytes.len() <= management::MAX, "import too large");
                    match serde_json::from_slice(&bytes) {
                        Ok(doc) => Change::Import(doc),
                        Err(e) => {
                            return Ok(output(
                                management::error(
                                    "invalid_input",
                                    &format!(
                                        "invalid document at line {}, column {}",
                                        e.line(),
                                        e.column()
                                    ),
                                ),
                                args.json,
                            ));
                        }
                    }
                }
                (None, Some(revision), None) => Change::Rollback(revision),
                (None, None, Some(edit)) => Change::Edit(edit),
                _ => {
                    return Ok(output(
                        management::error(
                            "invalid_input",
                            "supply one of --host, --file, --rollback-to",
                        ),
                        args.json,
                    ));
                }
            };
            Command::Plan(change)
        }
    };
    let request = Request {
        request_id: store::id(),
        version: 1,
        command,
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(Duration::from_secs(15), async {
                let mut socket = UnixStream::connect(state.join("admin.sock")).await?;
                management::send(&mut socket, &request).await?;
                management::receive(&mut socket).await
            })
            .await
        });
    let response = match result {
        Ok(Ok(value)) => value,
        _ => management::error(
            "outcome_unknown",
            "check service and state directory, then query status or repeat the same reviewed ID",
        ),
    };
    Ok(output(response, args.json))
}
fn output(value: serde_json::Value, json: bool) -> u8 {
    if json {
        println!("{value}");
    } else {
        println!("{value:#}");
    }
    match value["code"].as_str() {
        Some("ok") => 0,
        Some("stale_plan" | "expired_plan" | "unknown_plan") => 3,
        Some("forbidden") => 4,
        Some("outcome_unknown" | "commit_uncertain") => 5,
        Some("busy") => 6,
        _ => 2,
    }
}
