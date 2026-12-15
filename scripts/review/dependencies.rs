//! Verify both lockfiles. Only the service's normal and build dependencies
//! belong in the Linux inventory.

use super::digest;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const TARGET: &str = "aarch64-unknown-linux-gnu";

fn cargo(args: &[&str]) -> Result<String> {
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(args)
        .output()
        .context("run Cargo")?;
    ensure!(
        output.status.success(),
        "cargo {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[derive(Deserialize)]
struct Lock {
    package: Vec<LockedPackage>,
}

#[derive(Deserialize)]
struct LockedPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

fn check_archives(lock_path: &Path, caches: &[PathBuf]) -> Result<usize> {
    let lock: Lock = toml::from_str(&fs::read_to_string(lock_path)?)?;
    let mut count = 0;
    for package in lock.package {
        if package.source.is_none() {
            continue;
        }
        let name = format!("{}-{}.crate", package.name, package.version);
        let expected = package
            .checksum
            .with_context(|| format!("missing checksum for {name}"))?;
        let mut found = false;
        for cache in caches {
            let path = cache.join(&name);
            if path.try_exists()? {
                ensure!(
                    digest(fs::read(&path)?) == expected,
                    "checksum mismatch for {}",
                    path.display()
                );
                found = true;
            }
        }
        ensure!(found, "missing registry archive {name}");
        count += 1;
    }
    Ok(count)
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    manifest_path: PathBuf,
    license: Option<String>,
    repository: Option<String>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
}

fn source_commit(package: &Package) -> Result<String> {
    let path = package.manifest_path.with_file_name(".cargo_vcs_info.json");
    if !path.try_exists()? {
        return Ok(String::new());
    }
    let vcs: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    Ok(vcs["git"]["sha1"]
        .as_str()
        .with_context(|| format!("missing Git revision in {}", path.display()))?
        .to_owned())
}

pub fn run() -> Result<()> {
    for manifest in ["Cargo.toml", "tests/http3-client/Cargo.toml"] {
        cargo(&["fetch", "--locked", "--manifest-path", manifest])?;
    }
    let home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|p| p.join(".cargo")))
        .context("cannot locate Cargo home")?;
    let mut caches = Vec::new();
    for entry in fs::read_dir(home.join("registry/cache"))? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("index.crates.io-")
        {
            caches.push(entry.path());
        }
    }
    let archives = check_archives(Path::new("Cargo.lock"), &caches)?;
    let peer = check_archives(Path::new("tests/http3-client/Cargo.lock"), &caches)?;

    let metadata: Metadata = serde_json::from_str(&cargo(&[
        "metadata",
        "--frozen",
        "--format-version",
        "1",
        "--filter-platform",
        TARGET,
    ])?)?;
    let packages: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|p| ((p.name.as_str(), p.version.as_str()), p))
        .collect();
    let tree = cargo(&[
        "tree",
        "--frozen",
        "--target",
        TARGET,
        "-e",
        "normal,build",
        "--prefix",
        "none",
        "--format",
        "{p}|{f}",
    ])?;
    // A package can appear with different feature sets on build and target edges.
    let mut features = BTreeMap::new();
    for line in tree.lines().skip(1) {
        let (id, flags) = line.split_once('|').context("invalid Cargo tree row")?;
        let mut parts = id.split_whitespace();
        let name = parts.next().context("missing package name")?;
        let version = parts
            .next()
            .and_then(|v| v.strip_prefix('v'))
            .with_context(|| format!("missing package version in {id}"))?;
        features
            .entry((name, version))
            .or_insert_with(BTreeSet::new)
            .extend(flags.trim_end_matches(" (*)").split(','));
    }
    ensure!(!features.is_empty(), "empty Cargo tree");

    let mut csv = csv::Writer::from_writer(Vec::new());
    csv.write_record([
        "package",
        "version",
        "source_commit",
        "license",
        "build_script",
        "features",
        "upstream",
    ])?;
    let mut builds = 0;
    let mut names = BTreeMap::new();
    for (&(name, version), flags) in &features {
        let package = packages
            .get(&(name, version))
            .with_context(|| format!("no metadata for {name} {version}"))?;
        let build = package
            .targets
            .iter()
            .any(|t| t.kind.iter().any(|k| k == "custom-build"));
        builds += usize::from(build);
        *names.entry(name).or_insert(0) += 1;
        csv.write_record([
            name,
            version,
            &source_commit(package)?,
            package.license.as_deref().unwrap_or_default(),
            if build { "True" } else { "False" },
            &flags.iter().copied().collect::<Vec<_>>().join(" "),
            package.repository.as_deref().unwrap_or_default(),
        ])?;
    }
    fs::write("docs/dependencies.csv", csv.into_inner()?)?;
    let duplicates = names
        .into_iter()
        .filter_map(|(name, n)| (n > 1).then_some(name))
        .collect::<Vec<_>>();
    println!(
        "Archives checked {archives} Linux packages {} Build scripts {builds}",
        features.len()
    );
    println!("HTTP/3 client archives checked {peer}");
    println!("Duplicate names {duplicates:?}");
    Ok(())
}
