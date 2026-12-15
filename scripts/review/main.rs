//! Local verification tools. Run from the checkout root via Cargo.
mod dependencies;
mod history;
mod nginx_cases;

use anyhow::{Result, bail, ensure};
use std::{env, fmt::Write, fs, path::Path};

fn digest(data: impl AsRef<[u8]>) -> String {
    openssl::sha::sha256(data.as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Keep generated evidence outside its own manifest. Include both test-client
// build inputs even when they are not dependencies of the shipped binary.
fn collect(directory: &Path, paths: &mut Vec<String>) -> Result<()> {
    for item in fs::read_dir(directory)? {
        let item = item?;
        let path = item.path();
        if item.file_type()?.is_dir() {
            if item.file_name() != "target" {
                collect(&path, paths)?;
            }
        } else if item.file_type()?.is_file()
            && (matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rs" | "json" | "sh" | "service" | "yml" | "toml")
            ) || item.file_name() == "Cargo.lock")
        {
            paths.push(
                path.into_os_string()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("invalid source path"))?,
            );
        }
    }
    Ok(())
}

fn snapshot() -> Result<()> {
    let mut paths = vec![
        "Cargo.toml",
        "Cargo.lock",
        "README.md",
        "docs/agent.md",
        "docs/nginx-tests.sha256",
        ".gitignore",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    for directory in [
        "src",
        "tests",
        "examples",
        "packaging",
        "scripts",
        ".github",
    ] {
        collect(Path::new(directory), &mut paths)?;
    }
    paths.sort_unstable();
    let mut manifest = String::new();
    for path in paths {
        writeln!(manifest, "{}  {path}", digest(fs::read(&path)?))?;
    }
    fs::write("docs/snapshot.sha256", &manifest)?;
    println!("{}", digest(manifest));
    Ok(())
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let action = args.next();
    ensure!(args.next().is_none(), "expected one subcommand");
    match action.as_deref() {
        Some("history") => history::run(),
        Some("nginx-cases") => nginx_cases::run(),
        Some("dependencies") => dependencies::run(),
        Some("snapshot") => snapshot(),
        _ => bail!(
            "usage: cargo run --locked --example review -- history|nginx-cases|dependencies|snapshot"
        ),
    }
}
