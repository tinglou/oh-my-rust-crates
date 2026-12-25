//! Read the workspace `Cargo.lock` and classify every locked package source.
//!
//! The lockfile is read through the `cargo-lock` types re-exported by
//! `rustsec`, which also validates the lockfile syntax before the check
//! continues.

use std::path::Path;

use rustsec::Lockfile;
use rustsec::SourceId;
use semver::Version;

use super::model::{DepSourceKind, DirectDependency};

/// One package from `Cargo.lock` with a normalized source classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    /// Package name.
    pub name: String,
    /// Locked version.
    pub version: Version,
    /// Normalized source kind.
    pub source: DepSourceKind,
    /// Extra source detail (git URL, registry name, or path).
    pub source_detail: Option<String>,
}

/// Parsed lockfile plus the normalized package list.
pub struct LockGraph {
    /// Raw lockfile used for RUSTSEC advisory matching.
    pub lockfile: Lockfile,
    /// Every package in `Cargo.lock`, excluding the root virtual workspace
    /// entry (Cargo does not emit one, but keep the list purely package-based).
    pub packages: Vec<LockedPackage>,
}

/// Load `Cargo.lock` from `workspace_root`.
///
/// A missing or unparsable lockfile is a fatal error for `check`, because the
/// update, license, and advisory checks all need the resolved graph.
pub fn load(workspace_root: &Path) -> Result<LockGraph, String> {
    let path = workspace_root.join("Cargo.lock");
    if !path.is_file() {
        return Err(format!(
            "Cargo.lock was not found at {}. Run `cargo generate-lockfile` or build the workspace first.",
            path.display()
        ));
    }

    let lockfile = Lockfile::load(&path)
        .map_err(|error| format!("failed to parse {}: {error}", path.display()))?;

    let packages = lockfile
        .packages
        .iter()
        .map(|package| {
            let (source, source_detail) = classify_source(package.source.as_ref());
            LockedPackage {
                name: package.name.to_string(),
                version: package.version.clone(),
                source,
                source_detail,
            }
        })
        .collect();

    Ok(LockGraph { lockfile, packages })
}

/// Classify a lockfile source into the categories used by `check`.
pub fn classify_source(source: Option<&SourceId>) -> (DepSourceKind, Option<String>) {
    match source {
        None => (DepSourceKind::Path, None),
        Some(source) if source.is_default_registry() => (DepSourceKind::Registry, None),
        Some(source) if source.is_git() => {
            let detail = source.url().to_string();
            (DepSourceKind::Git, Some(detail))
        }
        Some(source) if source.is_registry() => (
            DepSourceKind::CustomRegistry,
            Some(source.display_registry_name()),
        ),
        Some(source) if source.is_path() => (DepSourceKind::Path, Some(source.url().to_string())),
        Some(source) => (DepSourceKind::Unknown, Some(source.to_string())),
    }
}

/// Find the locked package that corresponds to a direct dependency.
///
/// A lockfile can contain several versions of the same crate. Prefer packages
/// with the same source kind, then versions satisfying the declared
/// requirements; otherwise fall back to the highest locked version.
pub fn select_direct_package<'a>(
    dependency: &DirectDependency,
    packages: &'a [LockedPackage],
) -> Option<&'a LockedPackage> {
    let same_name: Vec<&LockedPackage> = packages
        .iter()
        .filter(|package| package.name == dependency.name)
        .collect();

    let same_source: Vec<&LockedPackage> = same_name
        .iter()
        .copied()
        .filter(|package| package.source == dependency.source)
        .collect();
    let candidates = if same_source.is_empty() {
        same_name
    } else {
        same_source
    };

    let requirements: Vec<semver::VersionReq> = dependency
        .requirements
        .iter()
        .filter_map(|text| semver::VersionReq::parse(text).ok())
        .collect();

    if !requirements.is_empty() {
        let matching: Vec<&LockedPackage> = candidates
            .iter()
            .copied()
            .filter(|package| {
                requirements
                    .iter()
                    .any(|requirement| requirement.matches(&package.version))
            })
            .collect();
        if let Some(package) = matching.iter().max_by(|a, b| a.version.cmp(&b.version)) {
            return Some(package);
        }
    }

    candidates
        .iter()
        .copied()
        .max_by(|a, b| a.version.cmp(&b.version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_workspace(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cargo-undep-check-lockfile-{}-{count}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_lockfile_is_fatal() {
        let root = temp_workspace("missing");
        let error = load(&root).err().unwrap();
        assert!(error.contains("Cargo.lock was not found"));
    }

    #[test]
    fn invalid_lockfile_is_fatal() {
        let root = temp_workspace("invalid");
        fs::write(root.join("Cargo.lock"), "not a lockfile\n").unwrap();
        let error = load(&root).err().unwrap();
        assert!(error.contains("failed to parse"));
    }

    #[test]
    fn classifies_registry_git_custom_and_path_sources() {
        let root = temp_workspace("sources");
        fs::write(
            root.join("Cargo.lock"),
            r#"version = 3

[[package]]
name = "local"
version = "0.1.0"

[[package]]
name = "serde"
version = "1.0.200"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000000"

[[package]]
name = "gitdep"
version = "0.2.0"
source = "git+https://example.com/gitdep.git#abcdef"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "custom"
version = "0.3.0"
source = "registry+https://example.com/custom-index"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"
"#,
        )
        .unwrap();

        let graph = load(&root).unwrap();
        assert_eq!(graph.packages.len(), 4);
        let find = |name: &str| {
            graph
                .packages
                .iter()
                .find(|package| package.name == name)
                .unwrap()
        };
        assert_eq!(find("local").source, DepSourceKind::Path);
        assert_eq!(find("serde").source, DepSourceKind::Registry);
        assert_eq!(find("gitdep").source, DepSourceKind::Git);
        assert!(
            find("gitdep")
                .source_detail
                .as_deref()
                .unwrap()
                .contains("example.com")
        );
        assert_eq!(find("custom").source, DepSourceKind::CustomRegistry);
        assert!(
            find("custom")
                .source_detail
                .as_deref()
                .unwrap()
                .contains("custom")
        );
    }

    #[test]
    fn selects_direct_package_using_requirement_and_source() {
        let packages = vec![
            LockedPackage {
                name: "demo".to_string(),
                version: Version::parse("1.0.0").unwrap(),
                source: DepSourceKind::Registry,
                source_detail: None,
            },
            LockedPackage {
                name: "demo".to_string(),
                version: Version::parse("1.5.0").unwrap(),
                source: DepSourceKind::Registry,
                source_detail: None,
            },
            LockedPackage {
                name: "demo".to_string(),
                version: Version::parse("0.9.0").unwrap(),
                source: DepSourceKind::Path,
                source_detail: Some("../demo".to_string()),
            },
        ];
        let dependency = DirectDependency {
            name: "demo".to_string(),
            requirements: vec!["^1.0".to_string()],
            members: vec!["app".to_string()],
            source: DepSourceKind::Registry,
            source_detail: None,
        };
        let selected = select_direct_package(&dependency, &packages).unwrap();
        assert_eq!(selected.version, Version::parse("1.5.0").unwrap());
        assert_eq!(selected.source, DepSourceKind::Registry);

        let pinned = DirectDependency {
            requirements: vec!["=1.0.0".to_string()],
            ..dependency
        };
        let selected = select_direct_package(&pinned, &packages).unwrap();
        assert_eq!(selected.version, Version::parse("1.0.0").unwrap());
    }
}
