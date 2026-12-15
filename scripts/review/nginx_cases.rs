//! Check reviewed assertions against the pinned NGINX test suite and history.
use super::{digest, history};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
struct Review {
    id: String,
    file: String,
    tap: usize,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    line: String,
    purpose: String,
    owner: String,
    implementation: String,
    nginx: String,
    vibegress: String,
    status: String,
    history: String,
    note: String,
}

fn sources() -> Result<HashMap<String, usize>> {
    let suite = Path::new("../vibegress-references/nginx-tests");
    let mut sources = HashMap::new();
    for line in fs::read_to_string("docs/nginx-tests.sha256")?.lines() {
        let mut fields = line.split_whitespace();
        let hash = fields.next().context("missing source digest")?;
        let path = fields.next().context("missing test path")?;
        ensure!(
            fields.next().is_none() && !sources.contains_key(path),
            "invalid or duplicate test path {path}"
        );
        let data = fs::read(suite.join(path)).with_context(|| path.to_owned())?;
        ensure!(digest(&data) == hash, "changed test source {path}");
        sources.insert(
            path.to_owned(),
            String::from_utf8_lossy(&data).lines().count(),
        );
    }
    let mut files = HashSet::new();
    for file in fs::read_dir(suite)? {
        let name = file?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".t") {
            files.insert(name);
        }
    }
    let tests: HashSet<_> = sources
        .keys()
        .filter(|p| p.ends_with(".t"))
        .cloned()
        .collect();
    ensure!(
        tests.len() == 515 && files == tests,
        "unexpected NGINX test inventory"
    );
    Ok(sources)
}

fn check(
    case: &Case,
    file: &str,
    sources: &HashMap<String, usize>,
    ids: &HashSet<String>,
) -> Result<()> {
    let id = &case.id;
    let (path, line) = match case.line.strip_prefix("lib:") {
        Some(line) => ("lib/Test/Nginx.pm", line),
        None => (file, case.line.as_str()),
    };
    let last = sources
        .get(path)
        .with_context(|| format!("unknown test source {path}"))?;
    let line = line
        .parse::<usize>()
        .with_context(|| format!("invalid line for {id}"))?;
    ensure!((1..=*last).contains(&line), "{id} points outside {path}");
    ensure!(
        !case.purpose.is_empty() && !case.owner.is_empty() && !case.note.is_empty(),
        "incomplete review for {id}"
    );
    ensure!(
        case.history.is_empty() || ids.contains(&case.history),
        "{id} references an unknown history entry"
    );
    let verified = !case.implementation.is_empty() && case.nginx == "pass";
    let valid = match case.status.as_str() {
        "verified-pass" => verified && case.vibegress == "pass",
        "verified-failure" => verified && matches!(case.vibegress.as_str(), "fail" | "variable"),
        "unadapted" | "missing" | "design-difference" | "not-applicable" | "blocked" => true,
        _ => false,
    };
    ensure!(valid, "invalid status or supporting results for {id}");
    Ok(())
}

pub fn run() -> Result<()> {
    let sources = sources()?;
    let ids = history::history_ids()?;
    let mut prefixes = HashSet::new();
    let mut reviewed = HashSet::new();
    let mut expected = HashMap::new();
    for review in csv::Reader::from_path("docs/nginx-reviews.csv")?.deserialize::<Review>() {
        let Review { id, file, tap } = review?;
        ensure!(
            file.ends_with(".t") && sources.contains_key(&file),
            "unknown test {file}"
        );
        ensure!(reviewed.insert(file.clone()), "duplicate review for {file}");
        for ordinal in 1..=tap {
            expected.insert(format!("{id}-{ordinal:02}"), file.clone());
        }
        ensure!(prefixes.insert(id), "duplicate review ID for {file}");
    }
    let mut statuses = Vec::new();
    for case in csv::Reader::from_path("docs/nginx-cases.csv")?.deserialize::<Case>() {
        let case = case?;
        let file = expected
            .remove(&case.id)
            .with_context(|| format!("duplicate or unexpected case {}", case.id))?;
        check(&case, &file, &sources, &ids)?;
        statuses.push(case.status);
    }
    ensure!(expected.is_empty(), "missing cases: {:?}", expected.keys());
    let files = reviewed.len();
    println!("Reviewed files {files} unreviewed {}", 515 - files);
    println!(
        "Reviewed assertions {} {}",
        statuses.len(),
        history::counts(statuses.iter().map(String::as_str))
    );
    Ok(())
}
