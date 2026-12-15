use crate::{
    store,
    tls::{Bundle, Challenge},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub policy: String,
    pub generation: u64,
    pub bundle: Option<Bundle>,
    pub challenge: Option<Challenge>,
    pub blocked: Option<String>,
    pub removed: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    policy: String,
    generation: u64,
    digest: String,
}

fn manifest(dir: &Path, policy: &str) -> std::path::PathBuf {
    dir.join(format!("{policy}.head"))
}
pub fn read(dir: &Path, policy: &str) -> Result<Snapshot> {
    let meta: Manifest = store::load(&manifest(dir, policy))?;
    ensure!(
        meta.policy == policy
            && meta.digest.len() == 64
            && meta.digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid manifest"
    );
    let data = store::read(&dir.join(&meta.digest))?;
    ensure!(store::digest(&data) == meta.digest, "invalid digest");
    let frame: Snapshot = serde_json::from_slice(&data)?;
    ensure!(
        frame.policy == policy && frame.generation == meta.generation,
        "generation mismatch"
    );
    Ok(frame)
}
pub fn publish(dir: &Path, frame: &Snapshot) -> Result<()> {
    let policy = &frame.policy;
    let path = manifest(dir, policy);
    let digest = store::digest(&serde_json::to_vec(frame)?);
    let previous = if path.try_exists()? {
        let old: Manifest = store::load(&path)?;
        if old.generation == frame.generation && old.digest == digest && read(dir, policy).is_ok() {
            return Ok(());
        }
        ensure!(
            old.generation < frame.generation
                || (old.generation == frame.generation && old.digest == digest),
            "refusing generation rollback or fork"
        );
        Some(old.digest)
    } else {
        None
    };
    store::save(&dir.join(&digest), frame)?;
    store::save(
        &path,
        &Manifest {
            policy: policy.clone(),
            generation: frame.generation,
            digest: digest.clone(),
        },
    )?;
    if let Some(old) = previous
        && old != digest
        && old.len() == 64
        && old.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(())
}

pub fn sync(state: &Path, remote: &Path, policy: &str, import: bool) -> Result<()> {
    ensure!(
        policy.len() == 64 && policy.bytes().all(|c| c.is_ascii_hexdigit()),
        "expected site policy ID"
    );
    let spool = state.join(if import { "inbox" } else { "outbox" });
    store::private(&spool)?;
    let _guard = store::lock(&spool.join(format!("{policy}.lock")))?;
    let (from, to) = if import {
        (remote, spool.as_path())
    } else {
        (spool.as_path(), remote)
    };
    let frame = read(from, policy)?;
    publish(to, &frame)?;
    store::save(
        &spool.join(format!("{policy}.ack")),
        &(frame.generation, store::now()),
    )?;
    Ok(())
}
