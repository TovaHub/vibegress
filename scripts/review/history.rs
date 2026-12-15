//! Inventory the pinned NGINX sources without assigning review verdicts.
use super::digest;
use anyhow::{Context, Result, ensure};
use regex::{Regex, RegexSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

const REFERENCES: &str = "../vibegress-references";
const LEDGER: &str = "docs/nginx-history.csv";
const INDEX: &str = "docs/nginx-sources.csv";
const CHANGES_SHA256: &str = "fc5192f7ecd4692937af808fbdeda2d229ff03f4029c9430da5a183866180bd7";
const TAGS: &[(&str, &str)] = &[
    ("h3", "HTTP/3|QUIC|QPACK"),
    ("h2", "HTTP/2|HPACK|http_v2"),
    ("tls", r"\bSSL|TLS|certificate|OCSP|OpenSSL"),
    ("resolver", "DNS|resolver|CNAME|resolv"),
    ("mail", r"\bmail\b|imap|smtp|pop3"),
    ("cache", "cache"),
    (
        "upstream",
        "backend|upstream|proxy|proxied|fastcgi|uwsgi|scgi",
    ),
    ("filesystem", "path|file|alias|directory|root"),
    (
        "control",
        "reload|reconfigur|configuration|startup|shutdown|signal|worker",
    ),
    ("http", "request|response|header|connection|URI|cookie"),
    ("build", "build|compiler|platform|windows"),
];

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    source: String,
    line: usize,
    #[serde(rename = "type")]
    kind: String,
    area: String,
    advisory: String,
    same_text_as: String,
    status: String,
    behavior: String,
    owner: String,
    finding: String,
    commit: String,
    regression: String,
}

#[derive(Deserialize, Serialize)]
struct Source {
    source: String,
    sha256: String,
    headings: Option<usize>,
    new_ids: usize,
}

fn inventory() -> Result<(Vec<Entry>, Vec<Source>)> {
    let stable = Regex::new(r"^CHANGES-[0-9]+\.[0-9]+$")?;
    let cve = Regex::new(r"CVE-[0-9]{4}-[0-9]+")?;
    let tags = RegexSetBuilder::new(TAGS.iter().map(|(_, pattern)| pattern))
        .case_insensitive(true)
        .build()?;
    let root = Path::new(REFERENCES);
    let mut files = Vec::new();
    for file in fs::read_dir(root).context(REFERENCES)? {
        let name = file?.file_name().to_string_lossy().into_owned();
        if name.starts_with("CHANGES-") {
            ensure!(stable.is_match(&name), "unexpected source {name}");
            files.push(name);
        }
    }
    // The first occurrence owns the ID, with mainline first and stable filenames descending.
    files.sort_unstable_by(|a, b| b.cmp(a));
    let mut rows = Vec::new();
    let mut index = Vec::new();
    let mut seen = HashSet::new();
    let mut texts = HashMap::<String, String>::new();
    let mut advisories = HashSet::new();
    for name in std::iter::once("CHANGES").chain(files.iter().map(String::as_str)) {
        let data = fs::read_to_string(root.join(name)).with_context(|| name.to_owned())?;
        let sha256 = digest(&data);
        let source = format!("https://nginx.org/en/{name}");
        let start = rows.len();
        let mut headings = 0;
        let mut version = "";
        let mut position = 0;
        let mut lines = data.lines().enumerate().peekable();
        while let Some((i, line)) = lines.next() {
            if let Some(heading) = line.strip_prefix("Changes with nginx ") {
                version = heading
                    .split_whitespace()
                    .next()
                    .context("missing NGINX version")?;
                position = 0;
                headings += 1;
            }
            let Some(first) = line.strip_prefix("    *) ") else {
                continue;
            };
            ensure!(!version.is_empty(), "missing heading in {name}");
            position += 1;
            let id = format!("{version}#{position}");
            if !seen.insert(id.clone()) {
                continue;
            }
            let mut words: Vec<_> = first.split_whitespace().collect();
            while let Some((_, more)) = lines.next_if(|(_, s)| s.starts_with("       ")) {
                words.extend(more.split_whitespace());
            }
            let text = words.join(" ");
            let kind = words.first().context("empty change")?.trim_end_matches(':');
            let area = tags
                .matches(&text)
                .iter()
                .next()
                .map_or("other", |i| TAGS[i].0);
            let ids: Vec<_> = cve.find_iter(&text).map(|m| m.as_str()).collect();
            advisories.extend(ids.iter().map(|s| s.to_string()));
            rows.push(Entry {
                id: id.clone(),
                source: source.clone(),
                line: i + 1,
                kind: kind.to_owned(),
                area: area.to_owned(),
                advisory: ids.join(" "),
                same_text_as: texts.get(&text).cloned().unwrap_or_default(),
                status: "pending".into(),
                ..Entry::default()
            });
            texts.entry(text).or_insert(id);
        }
        let new_ids = rows.len() - start;
        if name == "CHANGES" {
            ensure!(
                sha256 == CHANGES_SHA256 && (headings, new_ids) == (505, 2799),
                "unexpected CHANGES inventory"
            );
        }
        index.push(Source {
            source,
            sha256,
            headings: Some(headings),
            new_ids,
        });
    }

    let data = fs::read_to_string(root.join("advisories.html")).context("advisories.html")?;
    let source = "https://nginx.org/en/security_advisories.html";
    let start = rows.len();
    for (i, line) in data.lines().enumerate() {
        for id in cve
            .find_iter(line)
            .map(|m| m.as_str())
            .collect::<BTreeSet<_>>()
        {
            if advisories.insert(id.to_owned()) {
                rows.push(Entry {
                    id: id.to_owned(),
                    source: source.into(),
                    line: i + 1,
                    kind: "Advisory".into(),
                    area: "other".into(),
                    advisory: id.to_owned(),
                    status: "pending".into(),
                    ..Entry::default()
                });
            }
        }
    }
    index.push(Source {
        source: source.into(),
        sha256: digest(data),
        headings: None,
        new_ids: rows.len() - start,
    });
    Ok((rows, index))
}

fn ledger(data: &[u8]) -> Result<HashMap<String, Entry>> {
    let mut entries = HashMap::new();
    for row in csv::Reader::from_reader(data).deserialize::<Entry>() {
        let row = row.context(LEDGER)?;
        ensure!(
            !entries.contains_key(&row.id),
            "duplicate ID in {LEDGER}: {}",
            row.id
        );
        entries.insert(row.id.clone(), row);
    }
    Ok(entries)
}

pub(super) fn history_ids() -> Result<HashSet<String>> {
    Ok(ledger(&fs::read(LEDGER).context(LEDGER)?)?
        .into_keys()
        .collect())
}

fn merge(rows: &mut [Entry], mut old: HashMap<String, Entry>) -> Result<()> {
    for row in rows.iter_mut() {
        if let Some(prior) = old.remove(&row.id) {
            *row = prior;
        }
    }
    ensure!(old.is_empty(), "refusing to discard prior work");
    let ids: HashSet<_> = rows.iter().map(|r| &r.id).collect();
    ensure!(ids.len() == rows.len(), "duplicate history IDs");
    for row in rows.iter() {
        let id = &row.id;
        ensure!(
            row.same_text_as.is_empty() || ids.contains(&row.same_text_as),
            "{id} references an unknown entry"
        );
        if row.status != "pending" {
            ensure!(
                !row.behavior.is_empty() && !row.owner.is_empty() && !row.finding.is_empty(),
                "{id} has an incomplete review"
            );
        }
        if row.status == "verified" {
            ensure!(!row.regression.is_empty(), "{id} has no regression");
        }
    }
    Ok(())
}

fn existing(path: &str) -> Result<Vec<u8>> {
    match fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result.context(path.to_owned()),
    }
}

fn update(path: &str, old: &[u8], rows: &[impl Serialize]) -> Result<()> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    for row in rows {
        writer.serialize(row)?;
    }
    let data = writer.into_inner()?;
    if data != old {
        let mut file = tempfile::NamedTempFile::new_in("docs")?;
        file.write_all(&data)?;
        ensure!(existing(path)? == old, "{path} changed during review");
        file.persist(path)?;
    }
    Ok(())
}

pub(super) fn counts<'a>(statuses: impl Iterator<Item = &'a str>) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for status in statuses {
        if let Some((_, count)) = counts.iter_mut().find(|(s, _)| *s == status) {
            *count += 1;
        } else {
            counts.push((status, 1));
        }
    }
    let pairs: Vec<_> = counts.iter().map(|(s, n)| format!("'{s}': {n}")).collect();
    format!("{{{}}}", pairs.join(", "))
}

fn report(label: &str, rows: &[Entry], include: fn(&Entry) -> bool) {
    let group: Vec<_> = rows.iter().filter(|r| include(r)).collect();
    let statuses = counts(group.iter().map(|r| r.status.as_str()));
    let annotated = group.iter().filter(|r| !r.behavior.is_empty()).count();
    let commits = group.iter().filter(|r| !r.commit.is_empty()).count();
    let next = group
        .iter()
        .find(|r| r.behavior.is_empty())
        .map_or("-", |r| r.id.as_str());
    println!("{label} {} {statuses}", group.len());
    println!("  annotated {annotated}\n  commits {commits}\n  next unexamined {next}");
}

pub fn run() -> Result<()> {
    let history = existing(LEDGER)?;
    let sources = existing(INDEX)?;
    let (mut rows, index) = inventory()?;
    for old in csv::Reader::from_reader(&sources[..]).deserialize::<Source>() {
        let old = old.context(INDEX)?;
        ensure!(
            index
                .iter()
                .any(|s| s.source == old.source && s.sha256 == old.sha256),
            "missing or changed source {}",
            old.source
        );
    }
    merge(&mut rows, ledger(&history)?)?;
    update(INDEX, &sources, &index)?;
    update(LEDGER, &history, &rows)?;
    report("main", &rows, |r| r.source.ends_with("/CHANGES"));
    report("stable", &rows, |r| r.source.contains("/CHANGES-"));
    report("advisory-only", &rows, |r| r.kind == "Advisory");
    report("security bullets", &rows, |r| r.kind == "Security");
    report("inventory", &rows, |_| true);
    Ok(())
}
