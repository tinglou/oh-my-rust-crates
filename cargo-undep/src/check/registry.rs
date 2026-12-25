//! crates.io metadata fetching with a simple on-disk cache and `--offline` support.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use semver::Version;
use serde::Deserialize;

use super::model::{CrateInfo, MetadataResult, VersionInfo};
use super::time::parse_rfc3339;

const CRATES_IO_API: &str = "https://crates.io/api/v1/crates";
const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_WORKERS: usize = 8;

/// Resolve the cache directory used for crates.io metadata and the advisory database.
pub fn default_cache_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("CARGO_UNDEP_CACHE_DIR")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    if let Some(value) = std::env::var_os("XDG_CACHE_HOME")
        && !value.is_empty()
    {
        return PathBuf::from(value).join("cargo-undep");
    }
    #[cfg(windows)]
    if let Some(value) = std::env::var_os("LOCALAPPDATA")
        && !value.is_empty()
    {
        return PathBuf::from(value).join("cargo-undep").join("cache");
    }
    if let Some(value) = std::env::var_os("HOME")
        && !value.is_empty()
    {
        return PathBuf::from(value).join(".cache").join("cargo-undep");
    }
    std::env::temp_dir().join("cargo-undep-cache")
}

#[derive(Debug, Clone)]
pub struct RegistryClient {
    cache_dir: PathBuf,
    offline: bool,
    cache_ttl: Duration,
    agent: ureq::Agent,
}

impl RegistryClient {
    /// Create a client that stores metadata under `cache_dir/crates`.
    pub fn new(cache_dir: PathBuf, offline: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent(concat!("cargo-undep/", env!("CARGO_PKG_VERSION")))
            .build();
        let agent: ureq::Agent = config.into();
        Self {
            cache_dir,
            offline,
            cache_ttl: DEFAULT_CACHE_TTL,
            agent,
        }
    }

    /// Override the cache freshness duration.
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// Path of one cached crates.io metadata file.
    pub fn cache_file_path(cache_dir: &Path, name: &str) -> PathBuf {
        let safe = name.to_ascii_lowercase().replace(['/', '\\'], "_");
        cache_dir.join("crates").join(format!("{safe}.json"))
    }

    /// Fetch metadata for one crate, using the cache when possible.
    pub fn metadata(&self, name: &str) -> MetadataResult {
        let path = Self::cache_file_path(&self.cache_dir, name);
        let cached = read_cache(&path);

        if self.offline {
            return cached.unwrap_or_else(|| {
                MetadataResult::Unavailable("not cached (offline)".to_string())
            });
        }

        if let Some(cached) = &cached
            && !cache_expired(&path, self.cache_ttl)
        {
            return cached.clone();
        }

        match self.fetch_remote(name) {
            Ok((result, raw)) => {
                if let Some(raw) = raw {
                    let _ = write_cache(&path, &raw);
                }
                result
            }
            Err(error) => {
                if let Some(cached) = cached {
                    cached
                } else {
                    MetadataResult::Unavailable(error)
                }
            }
        }
    }

    fn fetch_remote(&self, name: &str) -> Result<(MetadataResult, Option<String>), String> {
        let url = format!("{CRATES_IO_API}/{name}");
        match self.agent.get(&url).call() {
            Ok(mut response) => {
                let body = response
                    .body_mut()
                    .read_to_string()
                    .map_err(|error| format!("failed to read response: {error}"))?;
                let parsed: ApiCrate = serde_json::from_str(&body)
                    .map_err(|error| format!("invalid metadata: {error}"))?;
                Ok((MetadataResult::Found(parsed.into_info()), Some(body)))
            }
            Err(ureq::Error::StatusCode(404)) => Ok((MetadataResult::NotFound, None)),
            Err(error) => Err(format!("request failed: {error}")),
        }
    }

    /// Fetch metadata for many crates, deduplicating names and using a small worker pool.
    pub fn fetch_many(&self, names: &[String]) -> HashMap<String, MetadataResult> {
        let mut unique: Vec<String> = names.to_vec();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return HashMap::new();
        }

        let workers = if self.offline {
            1
        } else {
            unique.len().min(MAX_WORKERS)
        };
        let queue = Arc::new(Mutex::new(VecDeque::from(unique)));
        let (sender, receiver) = mpsc::channel();

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let queue = Arc::clone(&queue);
                let sender = sender.clone();
                let client = self.clone();
                scope.spawn(move || {
                    loop {
                        let name = {
                            let mut queue = queue.lock().unwrap();
                            queue.pop_front()
                        };
                        let Some(name) = name else {
                            break;
                        };
                        let result = client.metadata(&name);
                        if sender.send((name, result)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(sender);

            let mut results = HashMap::new();
            for (name, result) in receiver {
                results.insert(name, result);
            }
            results
        })
    }
}

fn cache_expired(path: &Path, ttl: Duration) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return true;
    };
    let Ok(modified) = metadata.modified() else {
        return true;
    };
    modified.elapsed().map(|age| age > ttl).unwrap_or(true)
}

fn read_cache(path: &Path) -> Option<MetadataResult> {
    let text = fs::read_to_string(path).ok()?;
    let parsed: ApiCrate = serde_json::from_str(&text).ok()?;
    Some(MetadataResult::Found(parsed.into_info()))
}

fn write_cache(path: &Path, body: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, body)
}

#[derive(Debug, Deserialize)]
struct ApiCrate {
    #[serde(default)]
    versions: Vec<ApiVersion>,
}

#[derive(Debug, Deserialize)]
struct ApiVersion {
    num: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    yanked: bool,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    license_file: Option<String>,
    #[serde(default)]
    rust_version: Option<String>,
}

impl ApiCrate {
    fn into_info(self) -> CrateInfo {
        let versions = self
            .versions
            .into_iter()
            .filter_map(|version| {
                let parsed = Version::parse(&version.num).ok()?;
                let created_at = version
                    .created_at
                    .as_deref()
                    .and_then(parse_rfc3339);
                Some(VersionInfo {
                    version: parsed,
                    created_at,
                    yanked: version.yanked,
                    license: non_empty(version.license),
                    license_file: non_empty(version.license_file),
                    rust_version: non_empty(version.rust_version),
                })
            })
            .collect();
        CrateInfo { versions }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cargo-undep-check-cache-{}-{count}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_crates_io_fixture() {
        let json = r#"{
            "crate": {"id": "demo"},
            "versions": [
                {
                    "num": "1.0.0",
                    "created_at": "2024-01-01T00:00:00.000000Z",
                    "yanked": false,
                    "license": "MIT OR Apache-2.0",
                    "rust_version": "1.70"
                },
                {
                    "num": "2.0.0-beta.1",
                    "created_at": "2025-01-01T00:00:00Z",
                    "yanked": true,
                    "license": null,
                    "license_file": "LICENSE",
                    "rust_version": null
                }
            ]
        }"#;
        let parsed: ApiCrate = serde_json::from_str(json).unwrap();
        let info = parsed.into_info();
        assert_eq!(info.versions.len(), 2);
        assert_eq!(info.versions[0].version, Version::parse("1.0.0").unwrap());
        assert_eq!(
            info.versions[0].license.as_deref(),
            Some("MIT OR Apache-2.0")
        );
        assert_eq!(info.versions[0].rust_version.as_deref(), Some("1.70"));
        assert!(info.versions[0].created_at.is_some());
        assert!(info.versions[1].yanked);
        assert_eq!(info.versions[1].license, None);
        assert_eq!(info.versions[1].license_file.as_deref(), Some("LICENSE"));
    }

    #[test]
    fn offline_reads_cache_and_reports_missing_entries() {
        let cache_dir = temp_cache("offline");
        let crates_dir = cache_dir.join("crates");
        fs::create_dir_all(&crates_dir).unwrap();
        fs::write(
            crates_dir.join("demo.json"),
            r#"{"versions":[{"num":"1.2.3","yanked":false,"license":"MIT"}]}"#,
        )
        .unwrap();

        let client = RegistryClient::new(cache_dir, true);
        match client.metadata("demo") {
            MetadataResult::Found(info) => {
                assert_eq!(info.versions.len(), 1);
                assert_eq!(info.versions[0].version, Version::parse("1.2.3").unwrap());
            }
            other => panic!("unexpected metadata result: {other:?}"),
        }

        match client.metadata("missing") {
            MetadataResult::Unavailable(reason) => assert!(reason.contains("offline")),
            other => panic!("unexpected metadata result: {other:?}"),
        }

        let results = client.fetch_many(&["demo".into(), "demo".into(), "missing".into()]);
        assert_eq!(results.len(), 2);
        assert!(matches!(
            results.get("demo"),
            Some(MetadataResult::Found(_))
        ));
        assert!(matches!(
            results.get("missing"),
            Some(MetadataResult::Unavailable(_))
        ));
    }
}
