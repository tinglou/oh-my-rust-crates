//! RUSTSEC advisory database loading, caching, updating, and matching.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use flate2::read::GzDecoder;
use rustsec::Lockfile;
use rustsec::advisory::Informational;
use rustsec::database::{Database, Query};

use super::model::{AdvisoryDbStatus, SecurityFinding, SecurityKind};
use super::time::unix_seconds;

const ADVISORY_DB_URLS: &[&str] = &[
    "https://github.com/RustSec/advisory-db/archive/refs/heads/main.tar.gz",
    "https://github.com/RustSec/advisory-db/archive/refs/heads/master.tar.gz",
];
const MAX_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;
const FETCHED_MARKER: &str = ".cargo-undep-updated";

/// Result of the advisory check.
#[derive(Debug, Clone)]
pub struct AdvisoryCheck {
    /// Database status shown in the report.
    pub status: AdvisoryDbStatus,
    /// Advisory findings for the lockfile graph.
    pub findings: Vec<SecurityFinding>,
}

/// Load (and online, refresh) the advisory database, then audit `lockfile`.
pub fn check_advisories(
    cache_dir: &Path,
    lockfile: &Lockfile,
    offline: bool,
    now: SystemTime,
    direct_names: &HashSet<String>,
    cache_ttl_secs: i64,
) -> AdvisoryCheck {
    match ensure_database(cache_dir, offline, now, cache_ttl_secs) {
        Ok((db_dir, refreshed, warning)) => match Database::open(&db_dir) {
            Ok(database) => {
                let findings = collect_findings(&database, lockfile, direct_names);
                AdvisoryCheck {
                    status: AdvisoryDbStatus::Loaded {
                        path: db_dir,
                        refreshed,
                        warning,
                    },
                    findings,
                }
            }
            Err(error) => AdvisoryCheck {
                status: AdvisoryDbStatus::Unavailable(format!(
                    "cannot open {}: {error}",
                    db_dir.display()
                )),
                findings: Vec::new(),
            },
        },
        Err(error) => AdvisoryCheck {
            status: AdvisoryDbStatus::Unavailable(error),
            findings: Vec::new(),
        },
    }
}

fn ensure_database(
    cache_dir: &Path,
    offline: bool,
    now: SystemTime,
    cache_ttl_secs: i64,
) -> Result<(PathBuf, bool, Option<String>), String> {
    let db_dir = cache_dir.join("advisory-db");
    let existing = is_valid_db_dir(&db_dir);

    if offline {
        if existing {
            return Ok((db_dir, false, None));
        }
        return Err("not cached (offline); advisories not checked".to_string());
    }

    if existing && marker_is_fresh(cache_dir, now, cache_ttl_secs) {
        return Ok((db_dir, false, None));
    }

    match download_and_extract(cache_dir, &db_dir, now) {
        Ok(()) => Ok((db_dir, true, None)),
        Err(error) => {
            if existing {
                Ok((
                    db_dir,
                    false,
                    Some(format!("refresh failed, using cached copy: {error}")),
                ))
            } else {
                Err(format!("download failed: {error}"))
            }
        }
    }
}

fn is_valid_db_dir(db_dir: &Path) -> bool {
    db_dir.is_dir() && db_dir.join("crates").is_dir()
}

/// Age in seconds of a valid cached advisory database, when it has a marker.
pub fn cached_database_age_secs(cache_dir: &Path, now: SystemTime) -> Option<i64> {
    let db_dir = cache_dir.join("advisory-db");
    if !is_valid_db_dir(&db_dir) {
        return None;
    }
    let text = fs::read_to_string(db_dir.join(FETCHED_MARKER)).ok()?;
    let timestamp = text.trim().parse::<i64>().ok()?;
    let age = unix_seconds(now)?.checked_sub(timestamp)?;
    (age >= 0).then_some(age)
}

fn marker_is_fresh(cache_dir: &Path, now: SystemTime, cache_ttl_secs: i64) -> bool {
    cached_database_age_secs(cache_dir, now).is_some_and(|age| age <= cache_ttl_secs)
}

fn download_and_extract(cache_dir: &Path, db_dir: &Path, now: SystemTime) -> Result<(), String> {
    let bytes = download_archive()?;
    let temp_dir = cache_dir.join(format!(".advisory-db-tmp-{}", std::process::id()));
    if temp_dir.exists() {
        fs::remove_dir_all(&temp_dir)
            .map_err(|error| format!("failed to clean temporary directory: {error}"))?;
    }
    fs::create_dir_all(&temp_dir)
        .map_err(|error| format!("failed to create temporary directory: {error}"))?;

    let extract_result = extract_archive(&bytes, &temp_dir);
    if let Err(error) = extract_result {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(error);
    }

    if !is_valid_db_dir(&temp_dir) {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err("downloaded archive does not contain a crates directory".to_string());
    }

    if db_dir.exists() {
        fs::remove_dir_all(db_dir)
            .map_err(|error| format!("failed to replace old advisory database: {error}"))?;
    }
    fs::rename(&temp_dir, db_dir)
        .map_err(|error| format!("failed to move advisory database into cache: {error}"))?;
    if let Some(seconds) = unix_seconds(now) {
        let _ = fs::write(db_dir.join(FETCHED_MARKER), seconds.to_string());
    }
    Ok(())
}

fn download_archive() -> Result<Vec<u8>, String> {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(120)))
        .user_agent(concat!("cargo-undep/", env!("CARGO_PKG_VERSION")))
        .build();
    let agent: ureq::Agent = config.into();

    let mut errors = Vec::new();
    for url in ADVISORY_DB_URLS {
        match agent.get(*url).call() {
            Ok(mut response) => {
                let mut bytes = Vec::new();
                let mut reader = response
                    .body_mut()
                    .with_config()
                    .limit(MAX_DOWNLOAD_BYTES + 1)
                    .reader();
                if let Err(error) = reader.read_to_end(&mut bytes) {
                    errors.push(format!("{url}: failed to read response: {error}"));
                    continue;
                }
                if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
                    errors.push(format!("{url}: archive exceeded size limit"));
                    continue;
                }
                return Ok(bytes);
            }
            Err(error) => errors.push(format!("{url}: {error}")),
        }
    }
    Err(errors.join("; "))
}

fn extract_archive(bytes: &[u8], target: &Path) -> Result<(), String> {
    let decoder = GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| format!("failed to read advisory archive: {error}"))?;

    for entry in entries {
        let mut entry = entry.map_err(|error| format!("failed to read archive entry: {error}"))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|error| format!("invalid path in advisory archive: {error}"))?
            .into_owned();
        let mut relative = PathBuf::new();
        for (index, component) in path.components().enumerate() {
            if index == 0 {
                continue;
            }
            match component {
                Component::Normal(part) => relative.push(part),
                Component::CurDir => {}
                _ => {
                    return Err(format!(
                        "unsafe path in advisory archive: {}",
                        path.display()
                    ));
                }
            }
        }
        if relative.as_os_str().is_empty() {
            continue;
        }
        let destination = target.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
        }
        entry
            .unpack(&destination)
            .map_err(|error| format!("failed to extract {}: {error}", destination.display()))?;
    }
    Ok(())
}

fn collect_findings(
    database: &Database,
    lockfile: &Lockfile,
    direct_names: &HashSet<String>,
) -> Vec<SecurityFinding> {
    let mut findings = Vec::new();

    for vulnerability in database.query_vulnerabilities(lockfile, &Query::crate_scope()) {
        let package_name = vulnerability.package.name.to_string();
        findings.push(SecurityFinding {
            kind: SecurityKind::Vulnerability,
            id: vulnerability.advisory.id.as_str().to_string(),
            package: package_name.clone(),
            version: vulnerability.package.version.clone(),
            title: vulnerability.advisory.title.clone(),
            patched: vulnerability
                .versions
                .patched()
                .iter()
                .map(ToString::to_string)
                .collect(),
            direct: direct_names.contains(&package_name),
        });
    }

    let informational_query = Query::crate_scope().informational(true).clone();
    for vulnerability in database.query_vulnerabilities(lockfile, &informational_query) {
        let Some(informational) = vulnerability.advisory.informational.as_ref() else {
            continue;
        };
        let kind = match informational {
            Informational::Unsound => SecurityKind::Unsound,
            Informational::Unmaintained => SecurityKind::Unmaintained,
            Informational::Notice => SecurityKind::Notice,
            _ => SecurityKind::Notice,
        };
        let package_name = vulnerability.package.name.to_string();
        findings.push(SecurityFinding {
            kind,
            id: vulnerability.advisory.id.as_str().to_string(),
            package: package_name.clone(),
            version: vulnerability.package.version.clone(),
            title: vulnerability.advisory.title.clone(),
            patched: vulnerability
                .versions
                .patched()
                .iter()
                .map(ToString::to_string)
                .collect(),
            direct: direct_names.contains(&package_name),
        });
    }

    findings.sort_by(|a, b| {
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then(a.package.cmp(&b.package))
            .then(a.version.cmp(&b.version))
            .then(a.id.cmp(&b.id))
    });
    findings.dedup();
    findings
}

fn kind_rank(kind: SecurityKind) -> u8 {
    match kind {
        SecurityKind::Vulnerability => 0,
        SecurityKind::Unsound => 1,
        SecurityKind::Unmaintained => 2,
        SecurityKind::Notice => 3,
        SecurityKind::Yanked => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cargo-undep-check-advisory-{}-{count}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn fixture_db(cache_dir: &Path) {
        write(
            &cache_dir.join("advisory-db/crates/demo/RUSTSEC-2024-0001.md"),
            r#"```toml
[advisory]
id = "RUSTSEC-2024-0001"
package = "demo"
date = "2024-01-01"
url = "https://example.com/advisory"

[versions]
patched = [">= 1.2.0"]
```

# Demo vulnerability
A vulnerable demo crate.
"#,
        );
        write(
            &cache_dir.join("advisory-db/crates/demo/RUSTSEC-2024-0002.md"),
            r#"```toml
[advisory]
id = "RUSTSEC-2024-0002"
package = "demo"
date = "2024-01-02"
url = "https://example.com/advisory-2"
informational = "unmaintained"

[versions]
patched = []
```

# Demo unmaintained
This crate is unmaintained.
"#,
        );
        write(
            &cache_dir.join("advisory-db/crates/other/RUSTSEC-2024-0003.md"),
            r#"```toml
[advisory]
id = "RUSTSEC-2024-0003"
package = "other"
date = "2024-01-03"
informational = "unsound"

[versions]
patched = [">= 2.0.0"]
```

# Other unsound
Unsound API.
"#,
        );
    }

    fn lockfile(packages: &[(&str, &str)]) -> Lockfile {
        let mut text = String::from("version = 3\n");
        for (name, version) in packages {
            text.push_str(&format!(
                "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{}\"\n",
                "0".repeat(64)
            ));
        }
        text.parse().unwrap()
    }

    #[test]
    fn matches_vulnerabilities_and_informational_advisories() {
        let cache_dir = temp_dir("match");
        fixture_db(&cache_dir);
        let lock = lockfile(&[("demo", "1.0.0"), ("other", "1.5.0")]);
        let now = SystemTime::now();
        let direct: HashSet<String> = ["demo".to_string()].into_iter().collect();
        let check = check_advisories(&cache_dir, &lock, true, now, &direct, 24 * 60 * 60);

        assert!(matches!(check.status, AdvisoryDbStatus::Loaded { .. }));
        assert_eq!(check.findings.len(), 3);
        let vulnerability = check
            .findings
            .iter()
            .find(|finding| finding.kind == SecurityKind::Vulnerability)
            .unwrap();
        assert_eq!(vulnerability.id, "RUSTSEC-2024-0001");
        assert_eq!(vulnerability.package, "demo");
        assert!(vulnerability.direct);
        assert_eq!(vulnerability.patched, vec![">=1.2.0"]);

        let unmaintained = check
            .findings
            .iter()
            .find(|finding| finding.kind == SecurityKind::Unmaintained)
            .unwrap();
        assert_eq!(unmaintained.id, "RUSTSEC-2024-0002");
        assert_eq!(unmaintained.kind.tone(), super::super::model::Tone::Yellow);

        let unsound = check
            .findings
            .iter()
            .find(|finding| finding.kind == SecurityKind::Unsound)
            .unwrap();
        assert_eq!(unsound.id, "RUSTSEC-2024-0003");
        assert_eq!(unsound.package, "other");
        assert!(!unsound.direct);
    }

    #[test]
    fn offline_without_cache_reports_unavailable() {
        let cache_dir = temp_dir("missing");
        let lock = lockfile(&[("demo", "1.0.0")]);
        let check = check_advisories(
            &cache_dir,
            &lock,
            true,
            SystemTime::now(),
            &HashSet::new(),
            24 * 60 * 60,
        );
        match check.status {
            AdvisoryDbStatus::Unavailable(reason) => assert!(reason.contains("offline")),
            other => panic!("unexpected status: {other:?}"),
        }
        assert!(check.findings.is_empty());
    }
}
