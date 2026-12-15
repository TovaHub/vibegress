use crate::config::Document;
use anyhow::{Context, Result, ensure};
use aws_lc_rs::{digest, rand};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn id() -> String {
    let mut bytes = [0; 16];
    rand::fill(&mut bytes).expect("system random source");
    format!("{:032x}", u128::from_ne_bytes(bytes))
}
pub fn digest(data: &[u8]) -> String {
    digest::digest(&digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn private(dir: &Path) -> Result<()> {
    if !dir.try_exists()? {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(dir)?;
        File::open(
            dir.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
    }
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "expected private directory {}",
        dir.display()
    );
    Ok(())
}
pub fn lock(path: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    lock.try_lock().context("state already in use")?;
    Ok(lock)
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?.take(2_097_153).read_to_end(&mut data)?;
    ensure!(data.len() <= 2_097_152, "oversized file");
    Ok(data)
}
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&read(path)?)?)
}
pub fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    replace(path, &serde_json::to_vec(value)?, &mut false)
}
fn replace(path: &Path, bytes: &[u8], renamed: &mut bool) -> Result<()> {
    let dir = path.parent().context("file parent")?;
    let temp = dir.join(format!(".pending-{}", id()));
    let result = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&temp, path)?;
        *renamed = true;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

const KEEP: usize = 32;

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Record {
    format: u8,
    pub id: String,
    parent: Option<String>,
    pub committed: u64,
    pub receipt: Option<(u32, String)>,
    pub doc: Document,
    pub bindings: BTreeMap<String, String>,
}
impl Record {
    pub fn next(prev: Option<&Self>, doc: Document, receipt: Option<(u32, String)>) -> Self {
        let mut bindings = BTreeMap::new();
        for site in &doc.sites {
            let key = prev
                .filter(|r| {
                    r.doc
                        .sites
                        .iter()
                        .any(|s| s.host == site.host && s.https == site.https)
                })
                .and_then(|r| r.bindings.get(&site.host))
                .cloned()
                .unwrap_or_else(id);
            bindings.insert(site.host.clone(), key);
        }
        Self {
            format: 1,
            id: id(),
            parent: prev.map(|r| r.id.clone()),
            committed: now(),
            receipt,
            doc,
            bindings,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Head {
    format: u8,
    active: String,
    floor: String,
}
#[derive(Serialize, Deserialize)]
struct Checked<T> {
    data: T,
    sha256: String,
}
impl<T: Serialize> Checked<T> {
    fn new(data: T) -> Result<Self> {
        Ok(Self {
            sha256: digest(&serde_json::to_vec(&data)?),
            data,
        })
    }
    fn verify(self) -> Result<T> {
        ensure!(
            digest(&serde_json::to_vec(&self.data)?) == self.sha256,
            "invalid state checksum"
        );
        Ok(self.data)
    }
}

pub struct Store {
    pub path: PathBuf,
    _owner: File,
    pub history: VecDeque<Record>,
    pub uncertain: bool,
}
impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        private(&path)?;
        let owner = lock(&path.join("owner"))?;
        let mut store = Self {
            path,
            _owner: owner,
            history: VecDeque::new(),
            uncertain: false,
        };
        let pointer = store.path.join("head");
        if !pointer.try_exists()? {
            for entry in fs::read_dir(&store.path)? {
                ensure!(
                    entry?.file_name() == "owner",
                    "head missing in nonempty state"
                );
            }
            let first = Record::next(
                None,
                Document {
                    schema_version: 1,
                    sites: vec![],
                },
                None,
            );
            store.commit(first)?;
        } else {
            let head = load::<Checked<Head>>(&pointer)?.verify()?;
            ensure!(head.format == 1, "unknown head format");
            let mut next = head.active;
            loop {
                ensure!(
                    store.history.len() < KEEP
                        && next.len() == 32
                        && next.bytes().all(|c| c.is_ascii_hexdigit()),
                    "broken history"
                );
                let record = load::<Checked<Record>>(&store.path.join(&next))?.verify()?;
                ensure!(record.format == 1 && record.id == next, "invalid revision");
                let parent = record.parent.clone();
                store.history.push_back(record);
                if next == head.floor {
                    break;
                }
                next = parent.context("missing retained parent")?;
            }
        }
        Ok(store)
    }
    pub fn current(&self) -> &Record {
        self.history.front().expect("initialized store")
    }

    pub fn commit(&mut self, record: Record) -> Result<()> {
        ensure!(!self.uncertain, "restart to reconcile head");
        let path = self.path.join(&record.id);
        ensure!(!path.try_exists()?, "revision collision");
        save(&path, &Checked::new(&record)?)?;
        let floor = self
            .history
            .iter()
            .take(KEEP - 1)
            .next_back()
            .unwrap_or(&record)
            .id
            .clone();
        let head = Checked::new(Head {
            format: 1,
            active: record.id.clone(),
            floor,
        })?;
        replace(
            &self.path.join("head"),
            &serde_json::to_vec(&head)?,
            &mut self.uncertain,
        )?;
        self.uncertain = false;
        self.history.push_front(record);
        Ok(())
    }
    pub fn prune(&mut self) {
        while self.history.len() > KEEP {
            if let Some(old) = self.history.pop_back() {
                let _ = fs::remove_file(self.path.join(old.id));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orphan_and_missing_parent_are_distinct() {
        let path = std::env::temp_dir().join(id());
        let mut store = Store::open(path.clone()).unwrap();
        let first = store.current().clone();
        let next = Record::next(Some(&first), first.doc.clone(), Some((1, id())));
        save(&path.join(&next.id), &Checked::new(&next).unwrap()).unwrap();
        drop(store);
        store = Store::open(path.clone()).unwrap();
        assert_eq!(store.current().id, first.id);
        let accepted = Record::next(Some(&first), first.doc.clone(), Some((1, id())));
        store.commit(accepted).unwrap();
        drop(store);
        fs::remove_file(path.join(first.id)).unwrap();
        assert!(Store::open(path.clone()).is_err());
        fs::remove_dir_all(path).unwrap();
    }
}
