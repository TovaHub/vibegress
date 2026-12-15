use anyhow::{Result, ensure};
use hyper::http::uri::Authority;
use std::collections::BTreeMap;

pub fn host(input: &str) -> Result<String> {
    let canonical = idna::domain_to_ascii_strict(input.strip_suffix('.').unwrap_or(input))
        .map_err(|_| anyhow::anyhow!("invalid DNS name"))?;
    ensure!(
        !canonical.is_empty()
            && canonical.split('.').all(|x| !x.is_empty())
            && canonical.parse::<std::net::IpAddr>().is_err(),
        "a DNS name is required"
    );
    Ok(canonical)
}

pub fn pattern(input: &str) -> Result<String> {
    match input.strip_prefix("*.") {
        Some(suffix) => Ok(format!("*.{}", host(suffix)?)),
        None => host(input),
    }
}

pub fn authority(raw: &str) -> Result<(String, Option<u16>)> {
    ensure!(raw.is_ascii() && !raw.contains('@'), "invalid authority");
    let a: Authority = raw.parse()?;
    ensure!(
        !raw.contains(':') || a.port_u16().is_some_and(|p| p != 0),
        "invalid port"
    );
    Ok((host(a.host())?, a.port_u16()))
}

pub fn site<'a, T>(sites: &'a BTreeMap<String, T>, name: &str) -> Option<&'a T> {
    sites
        .get(name)
        .or_else(|| sites.get(&format!("*.{}", name.split_once('.')?.1)))
}

// Validate escapes without decoding them or including query bytes.
pub fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && path.match_indices('%').all(|(i, _)| {
            path.as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        })
}

pub fn route<'a, T>(routes: &'a BTreeMap<String, T>, path: &str) -> Option<(&'a String, &'a T)> {
    let mut segment = path;
    while !segment.is_empty() {
        if let Some(hit) = routes.get_key_value(segment) {
            return Some(hit);
        }
        segment = segment.rsplit_once('/')?.0;
    }
    routes.get_key_value("/")
}

// A matched prefix can expose a leading "//". Emit one initial slash
// without changing interior slashes, escapes or the query.
pub fn without_prefix(uri: &hyper::Uri, prefix: &str) -> Option<hyper::Uri> {
    let rest = uri.path_and_query()?.as_str().strip_prefix(prefix)?;
    format!("/{}", rest.trim_start_matches('/')).parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_paths() {
        assert!(valid_path("/%2f%2E/%25"));
        for path in ["relative", "/%", "/%1", "/%x2", "/%2x", "/%%20"] {
            assert!(!valid_path(path), "{path}");
        }
    }

    #[test]
    fn boundaries() {
        assert_eq!(host("BÜCHER.test.").unwrap(), "xn--bcher-kva.test");
        for bad in ["foo..", "foo:70000", "foo@bar", "x..y", "foo:"] {
            assert!(authority(bad).is_err(), "{bad}")
        }
        let sites = BTreeMap::from([("*.test".into(), 1), ("a.test".into(), 2)]);
        assert_eq!(site(&sites, "a.test"), Some(&2));
        assert_eq!(site(&sites, "a.b.test"), None);
        let paths = BTreeMap::from([("/api".into(), 1), ("/api/v".into(), 2)]);
        assert_eq!(route(&paths, "/api/v/z").unwrap().1, &2);
        assert!(route(&paths, "/api%2Fv").is_none());
        assert!(route(&paths, "/apix").is_none());
    }
}
