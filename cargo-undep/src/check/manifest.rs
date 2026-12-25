//! Extract direct dependencies, local package metadata, and project MSRV from
//! workspace manifests without invoking Cargo (which could touch `Cargo.lock`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use semver::Version;
use toml_edit::{Document, Item, TableLike, Value};

use super::model::{DepSourceKind, DirectDependency, ManifestInfo, VersionInfo};
use crate::workspace::{DEPENDENCY_SECTIONS, Workspace};

#[derive(Debug, Clone, Default)]
struct DepFields {
    version: Option<String>,
    path: Option<String>,
    git: Option<String>,
    registry: Option<String>,
    registry_index: Option<String>,
    package: Option<String>,
    workspace: bool,
}

#[derive(Debug, Clone)]
struct MemberPackage {
    name: Option<String>,
    rust_version: Option<Version>,
}

/// Values inherited through `[workspace.package]`.
#[derive(Debug, Clone, Default)]
struct WorkspaceDefaults {
    rust_version: Option<String>,
}

/// Collect direct dependencies and project MSRV for a loaded workspace.
pub fn collect(workspace: &Workspace) -> Result<ManifestInfo, String> {
    let root_text = fs::read_to_string(&workspace.manifest_path).map_err(|error| {
        format!(
            "failed to read {}: {error}",
            workspace.manifest_path.display()
        )
    })?;
    let root_doc: Document<String> = root_text.parse().map_err(|error| {
        format!(
            "failed to parse {}: {error}",
            workspace.manifest_path.display()
        )
    })?;

    let workspace_dependencies = collect_workspace_dependencies(&root_doc);
    let workspace_defaults = extract_workspace_defaults(&root_doc);
    let mut root_msrv = extract_project_msrv(&root_doc);
    let mut member_msrvs = Vec::new();

    let mut aggregated: BTreeMap<String, DirectDependency> = BTreeMap::new();

    for manifest_path in &workspace.member_manifests {
        let text = if manifest_path == &workspace.manifest_path {
            root_text.clone()
        } else {
            fs::read_to_string(manifest_path)
                .map_err(|error| format!("failed to read {}: {error}", manifest_path.display()))?
        };
        let document: Document<String> = text
            .parse()
            .map_err(|error| format!("failed to parse {}: {error}", manifest_path.display()))?;

        let package = extract_package(&document, &workspace_defaults);
        if let Some(package) = &package
            && let Some(msrv) = &package.rust_version
        {
            member_msrvs.push(msrv.clone());
        }

        let member_label = package
            .as_ref()
            .and_then(|package| package.name.clone())
            .unwrap_or_else(|| {
                manifest_path
                    .parent()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| manifest_path.display().to_string())
            });

        visit_dependency_entries(&document, |key, item| {
            let member_fields = parse_dep_fields(item);
            let (fields, from_workspace) = if member_fields.workspace {
                match workspace_dependencies.get(key) {
                    Some(base) => (base.clone(), true),
                    None => (
                        DepFields {
                            workspace: true,
                            ..DepFields::default()
                        },
                        true,
                    ),
                }
            } else {
                (member_fields.clone(), false)
            };

            let name = fields
                .package
                .clone()
                .or_else(|| member_fields.package.clone().filter(|_| !from_workspace))
                .unwrap_or_else(|| key.to_string());

            let (source, source_detail) = classify_source(&fields, from_workspace);

            let entry = aggregated
                .entry(name.clone())
                .or_insert_with(|| DirectDependency {
                    name: name.clone(),
                    requirements: Vec::new(),
                    members: Vec::new(),
                    source,
                    source_detail: source_detail.clone(),
                });

            if let Some(version) = fields.version.clone()
                && !entry.requirements.contains(&version)
            {
                entry.requirements.push(version);
            }
            if !entry.members.contains(&member_label) {
                entry.members.push(member_label.clone());
            }
        });
    }

    let mut direct: Vec<DirectDependency> = aggregated.into_values().collect();
    for dependency in &mut direct {
        dependency.requirements.sort();
        dependency.members.sort();
    }

    if root_msrv.is_none() {
        root_msrv = member_msrvs.into_iter().max();
    }

    Ok(ManifestInfo {
        direct,
        msrv: root_msrv,
    })
}

fn collect_workspace_dependencies(document: &Document<String>) -> BTreeMap<String, DepFields> {
    let mut result = BTreeMap::new();
    let Some(dependencies) = document
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(Item::as_table_like)
    else {
        return result;
    };

    for (name, item) in dependencies.iter() {
        result.insert(name.to_string(), parse_dep_fields(item));
    }
    result
}

fn extract_workspace_defaults(document: &Document<String>) -> WorkspaceDefaults {
    let Some(package) = document
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|workspace| workspace.get("package"))
        .and_then(Item::as_table_like)
    else {
        return WorkspaceDefaults::default();
    };
    WorkspaceDefaults {
        rust_version: table_str(package, "rust-version"),
    }
}

fn extract_package(
    document: &Document<String>,
    defaults: &WorkspaceDefaults,
) -> Option<MemberPackage> {
    let package = document.get("package")?.as_table_like()?;
    let name = table_str(package, "name");
    let rust_version = member_field_str(package, "rust-version", defaults.rust_version.as_ref())
        .and_then(|text| parse_rust_version(&text));
    Some(MemberPackage { name, rust_version })
}

/// Read a package field, resolving `field.workspace = true` from `[workspace.package]`.
fn member_field_str(
    table: &dyn TableLike,
    key: &str,
    workspace_default: Option<&String>,
) -> Option<String> {
    match table.get(key)? {
        Item::Value(Value::String(value)) => Some(value.value().to_string()),
        item if inherits_workspace(item) => workspace_default.cloned(),
        _ => None,
    }
}

fn inherits_workspace(item: &Item) -> bool {
    match item {
        Item::Value(Value::InlineTable(table)) => table
            .get("workspace")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        Item::Table(table) => table
            .get("workspace")
            .and_then(Item::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

fn extract_project_msrv(document: &Document<String>) -> Option<Version> {
    if let Some(msrv) = document
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|workspace| workspace.get("package"))
        .and_then(Item::as_table_like)
        .and_then(|package| table_str(package, "rust-version"))
        .and_then(|text| parse_rust_version(&text))
    {
        return Some(msrv);
    }
    document
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|package| table_str(package, "rust-version"))
        .and_then(|text| parse_rust_version(&text))
}

fn table_str(table: &dyn TableLike, key: &str) -> Option<String> {
    table.get(key).and_then(Item::as_str).map(str::to_string)
}

fn parse_dep_fields(item: &Item) -> DepFields {
    match item {
        Item::Value(Value::String(version)) => DepFields {
            version: Some(version.value().to_string()),
            ..DepFields::default()
        },
        _ => DepFields {
            version: field_str(item, "version"),
            path: field_str(item, "path"),
            git: field_str(item, "git"),
            registry: field_str(item, "registry"),
            registry_index: field_str(item, "registry-index"),
            package: field_str(item, "package"),
            workspace: field_bool(item, "workspace").unwrap_or(false),
        },
    }
}

fn field_str(item: &Item, key: &str) -> Option<String> {
    match item {
        Item::Value(Value::InlineTable(table)) => match table.get(key)? {
            Value::String(value) => Some(value.value().to_string()),
            _ => None,
        },
        Item::Table(table) => table.get(key).and_then(Item::as_str).map(str::to_string),
        _ => None,
    }
}

fn field_bool(item: &Item, key: &str) -> Option<bool> {
    match item {
        Item::Value(Value::InlineTable(table)) => table.get(key).and_then(Value::as_bool),
        Item::Table(table) => table.get(key).and_then(Item::as_bool),
        _ => None,
    }
}

fn classify_source(fields: &DepFields, from_workspace: bool) -> (DepSourceKind, Option<String>) {
    if let Some(path) = &fields.path {
        return (DepSourceKind::Path, Some(path.clone()));
    }
    if let Some(git) = &fields.git {
        return (DepSourceKind::Git, Some(git.clone()));
    }
    if let Some(index) = &fields.registry_index {
        return (DepSourceKind::CustomRegistry, Some(index.clone()));
    }
    if let Some(registry) = &fields.registry {
        if registry == "crates-io" {
            return (DepSourceKind::Registry, None);
        }
        return (DepSourceKind::CustomRegistry, Some(registry.clone()));
    }
    if fields.version.is_some() {
        return (DepSourceKind::Registry, None);
    }
    if from_workspace && fields.workspace && fields.version.is_none() && fields.path.is_none() {
        return (
            DepSourceKind::Unknown,
            Some("workspace dependency is not declared or has no source".to_string()),
        );
    }
    (DepSourceKind::Registry, None)
}

fn visit_dependency_entries<F>(document: &Document<String>, mut visit: F)
where
    F: FnMut(&str, &Item),
{
    for section in DEPENDENCY_SECTIONS {
        if let Some(table) = document.get(section).and_then(Item::as_table_like) {
            for (name, item) in table.iter() {
                visit(name, item);
            }
        }
    }

    if let Some(targets) = document.get("target").and_then(Item::as_table_like) {
        for (_, target) in targets.iter() {
            let Some(target) = target.as_table_like() else {
                continue;
            };
            for section in DEPENDENCY_SECTIONS {
                if let Some(table) = target.get(section).and_then(Item::as_table_like) {
                    for (name, item) in table.iter() {
                        visit(name, item);
                    }
                }
            }
        }
    }
}

/// Parse Cargo `rust-version` strings such as `1.70` and `1.70.0`.
pub fn parse_rust_version(text: &str) -> Option<Version> {
    let text = text.trim().trim_start_matches('=').trim_start_matches('v');
    if text.is_empty() {
        return None;
    }
    let mut parts = text.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = match parts.next() {
        Some(part) => part.parse::<u64>().ok()?,
        None => 0,
    };
    let patch = match parts.next() {
        Some(part) => part.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(Version::new(major, minor, patch))
}

/// Build a small version entry for tests and fixtures.
#[allow(dead_code)]
pub fn test_version(
    version: &str,
    license: Option<&str>,
    rust_version: Option<&str>,
) -> VersionInfo {
    VersionInfo {
        version: Version::parse(version).unwrap(),
        created_at: None,
        yanked: false,
        license: license.map(str::to_string),
        license_file: None,
        rust_version: rust_version.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn temp_workspace(name: &str) -> std::path::PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cargo-undep-check-manifest-{}-{count}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn collects_direct_dependencies_and_sources() {
        let root = temp_workspace("direct");
        write(
            &root.join("Cargo.toml"),
            r#"[workspace]
members = ["app"]

[workspace.package]
rust-version = "1.75"

[workspace.dependencies]
serde = { version = "1.0", package = "serde" }
local-dep = { path = "local-dep" }
"#,
        );
        write(
            &root.join("app/Cargo.toml"),
            r#"[package]
name = "app"
version = "0.1.0"
license = "MIT"

[dependencies]
serde = { workspace = true }
renamed = { package = "actual-crate", version = "2" }
git-dep = { git = "https://example.com/repo.git" }
custom = { version = "1", registry = "my-registry" }
local-dep = { workspace = true }

[target.'cfg(unix)'.dev-dependencies]
target-dep = "3"
"#,
        );
        write(
            &root.join("local-dep/Cargo.toml"),
            r#"[package]
name = "local-dep"
version = "0.2.0"
license = "MIT OR Apache-2.0"
"#,
        );

        let workspace = Workspace::load(&root.join("Cargo.toml")).unwrap();
        let info = collect(&workspace).unwrap();

        let names: Vec<&str> = info.direct.iter().map(|dep| dep.name.as_str()).collect();
        assert!(names.contains(&"serde"));
        assert!(names.contains(&"actual-crate"));
        assert!(names.contains(&"git-dep"));
        assert!(names.contains(&"custom"));
        assert!(names.contains(&"local-dep"));
        assert!(names.contains(&"target-dep"));

        let serde = info.direct.iter().find(|dep| dep.name == "serde").unwrap();
        assert_eq!(serde.source, DepSourceKind::Registry);
        assert_eq!(serde.requirements, vec!["1.0"]);

        let git = info
            .direct
            .iter()
            .find(|dep| dep.name == "git-dep")
            .unwrap();
        assert_eq!(git.source, DepSourceKind::Git);
        assert_eq!(
            git.source_detail.as_deref(),
            Some("https://example.com/repo.git")
        );

        let custom = info.direct.iter().find(|dep| dep.name == "custom").unwrap();
        assert_eq!(custom.source, DepSourceKind::CustomRegistry);
        assert_eq!(custom.source_detail.as_deref(), Some("my-registry"));

        let local = info
            .direct
            .iter()
            .find(|dep| dep.name == "local-dep")
            .unwrap();
        assert_eq!(local.source, DepSourceKind::Path);
        assert_eq!(local.source_detail.as_deref(), Some("local-dep"));

        assert_eq!(info.msrv, Some(Version::new(1, 75, 0)));
    }

    #[test]
    fn parses_partial_rust_versions() {
        assert_eq!(parse_rust_version("1.75"), Some(Version::new(1, 75, 0)));
        assert_eq!(parse_rust_version("1.75.2"), Some(Version::new(1, 75, 2)));
        assert_eq!(parse_rust_version("1"), Some(Version::new(1, 0, 0)));
        assert_eq!(parse_rust_version("not-a-version"), None);
    }
}
