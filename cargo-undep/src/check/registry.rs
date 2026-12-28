//! crates.io metadata fetching with a simple on-disk cache and `--offline` support.
//!
//! The fetch URL honors Cargo's source replacement configuration
//! (`[source.crates-io]` → `replace-with` → `[source.<name>].registry`) read from
//! Cargo config files (CARGO_HOME/config.toml, then `.cargo/config.toml`/`config`
//! from the workspace root down to the invocation directory). When no replacement
//! is configured, the official crates.io API is used.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use semver::Version;
use serde::Deserialize;
use toml_edit::{Document, Item};

use super::model::{CrateInfo, MetadataResult, VersionInfo};
use super::time::parse_rfc3339;

const DEFAULT_CRATES_IO_API: &str = "https://crates.io/api/v1/crates";
const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_WORKERS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MirrorStatus {
    Untested,
    Available,
    Unavailable,
}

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
    base_url: String,
    mirror_status: Arc<Mutex<MirrorStatus>>,
}

impl RegistryClient {
    /// Create a client that stores metadata under `cache_dir/crates`.
    ///
    /// `base_url` is the crates.io-compatible API base, for example
    /// `https://crates.io/api/v1/crates` or a mirror such as
    /// `https://mirrors.ustc.edu.cn/crates.io-index/api/v1/crates`.
    pub fn new(cache_dir: PathBuf, offline: bool, base_url: &str) -> Self {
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
            base_url: base_url.to_string(),
            mirror_status: Arc::new(Mutex::new(MirrorStatus::Untested)),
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

        self.fetch_and_cache(name, &path, cached)
    }

    /// Re-fetch metadata for one crate, ignoring the cache TTL.
    ///
    /// Used when cached metadata does not contain a locked version, for example
    /// after `Cargo.lock` was updated within the cache TTL. Offline mode still
    /// returns only the cached copy, and a failed request falls back to it.
    pub fn refresh_metadata(&self, name: &str) -> MetadataResult {
        let path = Self::cache_file_path(&self.cache_dir, name);
        let cached = read_cache(&path);

        if self.offline {
            return cached.unwrap_or_else(|| {
                MetadataResult::Unavailable("not cached (offline)".to_string())
            });
        }

        self.fetch_and_cache(name, &path, cached)
    }

    fn fetch_and_cache(
        &self,
        name: &str,
        path: &Path,
        cached: Option<MetadataResult>,
    ) -> MetadataResult {
        match self.fetch_remote(name) {
            Ok((result, raw)) => {
                if let Some(raw) = raw {
                    let _ = write_cache(path, &raw);
                }
                result
            }
            Err(error) => cached.unwrap_or_else(|| MetadataResult::Unavailable(error)),
        }
    }

    fn fetch_from(
        &self,
        base_url: &str,
        name: &str,
    ) -> Result<(MetadataResult, Option<String>), String> {
        let full_url = format!(
            "{base_url}/{name}",
            base_url = base_url.trim_end_matches('/')
        );
        match self.agent.get(&full_url).call() {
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

    fn fetch_remote(&self, name: &str) -> Result<(MetadataResult, Option<String>), String> {
        let is_mirror =
            self.base_url.trim_end_matches('/') != DEFAULT_CRATES_IO_API.trim_end_matches('/');
        if !is_mirror {
            return self.fetch_from(DEFAULT_CRATES_IO_API, name);
        }

        // Probe the configured mirror once per client. The first request holds
        // the state lock so concurrent workers wait instead of all hitting a
        // misconfigured or missing mirror API.
        let mut status = self.mirror_status.lock().unwrap();
        match *status {
            MirrorStatus::Unavailable => {
                drop(status);
                self.fetch_from(DEFAULT_CRATES_IO_API, name)
            }
            MirrorStatus::Available => {
                drop(status);
                match self.fetch_from(&self.base_url, name) {
                    Ok((MetadataResult::NotFound, _)) | Err(_) => {
                        // A missing crate on the mirror: confirm on crates.io.
                        self.fetch_from(DEFAULT_CRATES_IO_API, name)
                    }
                    result => result,
                }
            }
            MirrorStatus::Untested => {
                let mirror_result = self.fetch_from(&self.base_url, name);
                let mirror_works = matches!(mirror_result, Ok((MetadataResult::Found(_), _)));
                *status = if mirror_works {
                    MirrorStatus::Available
                } else {
                    MirrorStatus::Unavailable
                };
                drop(status);
                if mirror_works {
                    mirror_result
                } else {
                    self.fetch_from(DEFAULT_CRATES_IO_API, name)
                }
            }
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
                let created_at = version.created_at.as_deref().and_then(parse_rfc3339);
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

/// Resolve the crates.io-compatible API base URL honoring Cargo's source
/// replacement configuration.
///
/// Reads Cargo config files in the same hierarchy Cargo uses:
/// `$CARGO_HOME/config.toml` (or `config`), then `.cargo/config.toml`/`.cargo/config`
/// from the filesystem root down to `workspace_root` (closer directories override
/// farther ones, `.toml` wins over `config` in the same directory).
///
/// Workspace-local config takes precedence over system/CARGO_HOME config:
/// a `[source.crates-io].replace-with` or `[source.<name>].registry` defined
/// closer to the workspace overrides any defined in CARGO_HOME.
///
/// If `[source.crates-io].replace-with` names another source and that source has
/// a `registry` URL, the registry URL is used as the API base (appended with
/// `/api/v1/crates`). Otherwise the official crates.io API is returned.
///
/// When `stop_at` is set, ancestor traversal stops before that directory, so
/// `.cargo` config at or above it is not read. `cargo_home` is still loaded.
pub fn resolve_crates_io_api_url(
    workspace_root: &Path,
    cargo_home: Option<&Path>,
    stop_at: Option<&Path>,
) -> String {
    let mut replace_with: Option<String> = None;
    let mut registries: Vec<(String, String)> = Vec::new(); // (source_name, registry_url)

    if let Some(home) = cargo_home {
        load_source_config(home, &mut replace_with, &mut registries);
    }
    let mut ancestors: Vec<&Path> = workspace_root
        .ancestors()
        .take_while(|dir| stop_at != Some(*dir))
        .collect();
    for dir in ancestors.drain(..).rev() {
        load_source_config(&dir.join(".cargo"), &mut replace_with, &mut registries);
    }

    let Some(source_name) = replace_with else {
        return DEFAULT_CRATES_IO_API.to_string();
    };
    // Last definition wins (workspace-local overrides CARGO_HOME).
    for (name, registry) in registries.iter().rev() {
        if name == &source_name {
            let base = strip_sparse_scheme(registry);
            let base = base.trim_end_matches('/');
            return format!("{base}/api/v1/crates");
        }
    }
    DEFAULT_CRATES_IO_API.to_string()
}

/// Strip Cargo's `sparse+` URL scheme prefix so the result is a plain
/// `https://`/`http://` URL that HTTP clients (e.g. `ureq`) can use.
///
/// Cargo's sparse registry URLs look like `sparse+https://mirror.example.com/`,
/// but the actual HTTP API is served at `https://mirror.example.com/`.
fn strip_sparse_scheme(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("sparse+https://") {
        return format!("https://{rest}");
    }
    if let Some(rest) = url.strip_prefix("sparse+http://") {
        return format!("http://{rest}");
    }
    url.to_string()
}

pub(crate) fn cargo_home_dir() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("CARGO_HOME")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value));
    }
    #[cfg(windows)]
    if let Some(value) = std::env::var_os("USERPROFILE")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value).join(".cargo"));
    }
    if let Some(value) = std::env::var_os("HOME")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value).join(".cargo"));
    }
    None
}

fn load_source_config(
    dir: &Path,
    replace_with: &mut Option<String>,
    registries: &mut Vec<(String, String)>,
) {
    // Legacy `config` is read first; `config.toml` takes precedence when both
    // exist in the same directory.
    load_source_config_file(&dir.join("config"), replace_with, registries);
    load_source_config_file(&dir.join("config.toml"), replace_with, registries);
}

fn load_source_config_file(
    path: &Path,
    replace_with: &mut Option<String>,
    registries: &mut Vec<(String, String)>,
) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(document) = text.parse::<Document<String>>() else {
        return;
    };

    // [source.crates-io] replace-with = "..."
    // Workspace-local config overrides CARGO_HOME, so always overwrite.
    if let Some(name) = document
        .get("source")
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("crates-io"))
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("replace-with"))
        .and_then(Item::as_str)
    {
        *replace_with = Some(name.to_string());
    }

    // [source.<name>] registry = "..."
    if let Some(source_table) = document.get("source").and_then(Item::as_table_like) {
        for (name, item) in source_table.iter() {
            if let Some(registry) = item
                .as_table_like()
                .and_then(|table| table.get("registry"))
                .and_then(Item::as_str)
            {
                registries.push((name.to_string(), registry.to_string()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    fn serve_once(body: &'static str) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut buf = [0u8; 2048];
                        let _ = stream.read(&mut buf);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                        return;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        (format!("http://{addr}/api/v1/crates"), handle)
    }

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

        let client = RegistryClient::new(cache_dir, true, DEFAULT_CRATES_IO_API);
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

    #[test]
    fn refresh_metadata_ignores_cache_ttl_and_updates_cache() {
        let cache_dir = temp_cache("refresh");
        let crates_dir = cache_dir.join("crates");
        fs::create_dir_all(&crates_dir).unwrap();
        fs::write(
            crates_dir.join("demo.json"),
            r#"{"versions":[{"num":"1.0.0","yanked":false,"license":"MIT"}]}"#,
        )
        .unwrap();
        let body = r#"{"versions":[{"num":"1.0.0","yanked":false,"license":"MIT"},{"num":"1.1.0","yanked":false,"license":"MIT"}]}"#;
        let (base_url, server) = serve_once(body);
        let client = RegistryClient::new(cache_dir.clone(), false, &base_url)
            .with_cache_ttl(Duration::from_secs(24 * 60 * 60));

        // The cached copy is fresh, so a normal lookup does not fetch 1.1.0.
        match client.metadata("demo") {
            MetadataResult::Found(info) => assert_eq!(info.versions.len(), 1),
            other => panic!("unexpected metadata result: {other:?}"),
        }

        match client.refresh_metadata("demo") {
            MetadataResult::Found(info) => {
                assert_eq!(info.versions.len(), 2);
                assert_eq!(info.versions[1].version, Version::parse("1.1.0").unwrap());
            }
            other => panic!("unexpected metadata result: {other:?}"),
        }
        server.join().unwrap();

        let cached =
            fs::read_to_string(RegistryClient::cache_file_path(&cache_dir, "demo")).unwrap();
        assert!(cached.contains("1.1.0"));
        let _ = fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn refresh_metadata_respects_offline_mode() {
        let cache_dir = temp_cache("refresh-offline");
        let crates_dir = cache_dir.join("crates");
        fs::create_dir_all(&crates_dir).unwrap();
        fs::write(
            crates_dir.join("demo.json"),
            r#"{"versions":[{"num":"1.0.0","yanked":false,"license":"MIT"}]}"#,
        )
        .unwrap();

        let client = RegistryClient::new(cache_dir.clone(), true, DEFAULT_CRATES_IO_API);
        match client.refresh_metadata("demo") {
            MetadataResult::Found(info) => {
                assert_eq!(info.versions.len(), 1);
                assert_eq!(info.versions[0].version, Version::parse("1.0.0").unwrap());
            }
            other => panic!("unexpected metadata result: {other:?}"),
        }
        match client.refresh_metadata("missing") {
            MetadataResult::Unavailable(reason) => assert!(reason.contains("offline")),
            other => panic!("unexpected metadata result: {other:?}"),
        }
        let _ = fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn resolve_api_url_uses_mirror_when_configured() {
        let base = temp_cache("mirror-url");
        let cargo_home = base.join("cargo-home");
        let workspace = base.join("workspace");
        fs::create_dir_all(&workspace).unwrap();

        write(
            &cargo_home.join("config.toml"),
            r#"[source.crates-io]
replace-with = "ustc"
[source.ustc]
registry = "https://mirrors.ustc.edu.cn/crates.io-index"
"#,
        );

        let url = resolve_crates_io_api_url(&workspace, Some(&cargo_home), Some(&base));
        assert_eq!(
            url,
            "https://mirrors.ustc.edu.cn/crates.io-index/api/v1/crates"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_api_url_defaults_to_crates_io_without_mirror() {
        let base = temp_cache("no-mirror");
        let cargo_home = base.join("cargo-home");
        let workspace = base.join("workspace");
        fs::create_dir_all(&workspace).unwrap();

        // No config at all -> default crates.io API.
        let url = resolve_crates_io_api_url(&workspace, Some(&cargo_home), Some(&base));
        assert_eq!(url, DEFAULT_CRATES_IO_API);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_api_url_local_config_overrides_cargo_home() {
        let base = temp_cache("local-overrides");
        let cargo_home = base.join("cargo-home");
        let workspace = base.join("workspace");
        fs::create_dir_all(&workspace).unwrap();

        write(
            &cargo_home.join("config.toml"),
            r#"[source.crates-io]
replace-with = "home-mirror"
[source.home-mirror]
registry = "https://home-mirror.example.com"
"#,
        );
        write(
            &workspace.join(".cargo/config.toml"),
            r#"[source.crates-io]
replace-with = "local-mirror"
[source.local-mirror]
registry = "https://local-mirror.example.com"
"#,
        );

        // Workspace-local config takes precedence over CARGO_HOME.
        let url = resolve_crates_io_api_url(&workspace, Some(&cargo_home), Some(&base));
        assert_eq!(url, "https://local-mirror.example.com/api/v1/crates");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn strip_sparse_scheme_removes_prefix() {
        assert_eq!(
            strip_sparse_scheme("sparse+https://rsproxy.cn/index/"),
            "https://rsproxy.cn/index/"
        );
        assert_eq!(
            strip_sparse_scheme("sparse+http://mirror.example.com/"),
            "http://mirror.example.com/"
        );
        assert_eq!(
            strip_sparse_scheme("https://crates.io/index/"),
            "https://crates.io/index/"
        );
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }
}
