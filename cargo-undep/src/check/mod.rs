//! Read-only dependency check: updates, staleness, MSRV, RUSTSEC advisories,
//! and license policy.
//!
//! The command never writes `Cargo.toml` or `Cargo.lock`. Fatal errors are
//! limited to an unreadable workspace manifest, a missing/invalid
//! `Cargo.lock`, or invalid arguments. Every per-package problem (missing
//! network data, unsupported sources, advisory database failures, license
//! issues, and so on) is reported as data in [`CheckReport`] instead of
//! aborting the check.

pub mod advisories;
pub mod config;
pub mod license;
pub mod lockfile;
pub mod manifest;
pub mod model;
pub mod outdated;
pub mod registry;
pub mod report;
pub(crate) mod time;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use semver::Version;

use crate::workspace::Workspace;
use lockfile::LockedPackage;
use model::{
    AdvisoryDbStatus, CheckReport, CrateInfo, DepSourceKind, DependencyRow, LicenseChange,
    LicenseFinding, LicenseFindingKind, LicenseRisk, MetadataResult, Notice, SecurityFinding,
    SecurityKind, SkippedItem, Tone,
};
use registry::RegistryClient;

/// Options for the `check` command.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// Render the compact colored table.
    pub table: bool,
    /// Do not use the network; read cached metadata only.
    pub offline: bool,
    /// Include transitive dependency update rows.
    pub all: bool,
    /// Stale threshold in days.
    pub stale_days: u64,
    /// Ignore updates published fewer than this many days ago. When `None`, read
    /// Cargo's `registry.global-min-publish-age` config and fall back to 3 days.
    pub min_publish_age_days: Option<u64>,
    /// Advisory database cache TTL in days (0 disables auto-offline for advisories).
    pub cache_max_age_days: u64,
    /// Show extra members/requirements details.
    pub verbose: bool,
    /// Override the cache directory (tests).
    pub cache_dir: Option<PathBuf>,
    /// Override "now" for deterministic age tests.
    pub now: Option<SystemTime>,
    /// Override automatic TTY/`NO_COLOR` color detection (tests).
    pub use_color: Option<bool>,
    /// Print online waiting hints to stderr.
    pub progress: bool,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            table: false,
            offline: false,
            all: false,
            stale_days: 365,
            min_publish_age_days: None,
            cache_max_age_days: 7,
            verbose: false,
            cache_dir: None,
            now: None,
            use_color: None,
            progress: false,
        }
    }
}

/// Run the read-only check and print the report.
pub fn run(workspace: &Workspace, options: &CheckOptions) -> Result<(), String> {
    let mut options = options.clone();
    options.progress = true;
    let report = build_report(workspace, &options)?;
    let use_color = options.use_color.unwrap_or_else(report::color_enabled);
    let render_options = report::RenderOptions {
        table: options.table,
        use_color,
        verbose: options.verbose,
    };
    let rendered = report::render(&report, &render_options);
    print!("{rendered}");
    Ok(())
}

/// Build a complete check report. Only fatal workspace/lockfile errors return
/// `Err`.
pub fn build_report(workspace: &Workspace, options: &CheckOptions) -> Result<CheckReport, String> {
    let show_progress = options.progress;
    let now = options.now.unwrap_or_else(SystemTime::now);
    let manifest_info = manifest::collect(workspace)?;
    let lock_graph = lockfile::load(&workspace.root_dir)?;
    let cache_dir = options
        .cache_dir
        .clone()
        .unwrap_or_else(registry::default_cache_dir);
    let project_msrv = manifest_info.msrv.clone().or_else(detect_toolchain_version);
    let min_publish_age_secs =
        config::resolve_min_publish_age_secs(&workspace.root_dir, options.min_publish_age_days);

    let direct_names: HashSet<String> = manifest_info
        .direct
        .iter()
        .map(|dependency| dependency.name.clone())
        .collect();

    let mut fetch_names: Vec<String> = lock_graph
        .packages
        .iter()
        .filter(|package| package.source == DepSourceKind::Registry)
        .map(|package| package.name.clone())
        .collect();
    fetch_names.sort();
    fetch_names.dedup();

    // Metadata cache TTL follows --min-publish-age (whether to re-download crate
    // metadata). Advisory database TTL follows --cache-max-age.
    let metadata_cache_ttl_secs = if min_publish_age_secs > 0 {
        min_publish_age_secs
    } else {
        24 * 60 * 60
    };
    let cache_snapshot_age_secs = if options.offline || min_publish_age_secs == 0 {
        None
    } else {
        fresh_cache_snapshot(&cache_dir, &fetch_names, now, metadata_cache_ttl_secs)
    };
    let auto_offline = cache_snapshot_age_secs.is_some();
    let offline = options.offline || auto_offline;

    // Advisory database cache TTL follows --cache-max-age.
    let advisory_db_cache_ttl_secs = cache_ttl_secs(options.cache_max_age_days);

    if show_progress && !offline && !fetch_names.is_empty() {
        let count = fetch_names.len();
        let noun = if count == 1 { "crate" } else { "crates" };
        eprintln!("Fetching crates.io metadata for {count} {noun}...");
    }

    let api_url = registry::resolve_crates_io_api_url(
        &workspace.root_dir,
        registry::cargo_home_dir().as_deref(),
        None,
    );
    let cache_ttl = Duration::from_secs(metadata_cache_ttl_secs as u64);
    let client =
        RegistryClient::new(cache_dir.clone(), offline, &api_url).with_cache_ttl(cache_ttl);
    // Auto-offline only reflects a fresh cache; a locked version missing from
    // that cache may still be fetched unless the user explicitly passed --offline.
    let refresh_client = (offline && !options.offline)
        .then(|| RegistryClient::new(cache_dir.clone(), false, &api_url).with_cache_ttl(cache_ttl));
    let mut metadata = client.fetch_many(&fetch_names);

    // Path-source crates are local workspace/path packages, not registry
    // dependencies; ignore them for advisory matching as well.
    let mut advisory_lockfile = lock_graph.lockfile.clone();
    advisory_lockfile.packages.retain(|package| {
        lockfile::classify_source(package.source.as_ref()).0 != DepSourceKind::Path
    });
    if show_progress
        && !offline
        && !advisories::cached_database_age_secs(&cache_dir, now)
            .is_some_and(|age| age <= advisory_db_cache_ttl_secs)
    {
        eprintln!("Fetching RUSTSEC advisories...");
    }

    let advisory = advisories::check_advisories(
        &cache_dir,
        &advisory_lockfile,
        offline,
        now,
        &direct_names,
        advisory_db_cache_ttl_secs,
    );
    let advisory_db = advisory.status;
    let mut security = advisory.findings;

    let mut skipped = Vec::new();
    let mut skipped_seen = HashSet::new();
    if let AdvisoryDbStatus::Unavailable(reason) = &advisory_db {
        push_skipped(
            &mut skipped,
            &mut skipped_seen,
            "ADVISORY DB",
            "-",
            None,
            reason.clone(),
        );
    }

    // Sweep the whole lockfile graph for yanked locked versions and licenses.
    let mut yanked_seen: HashSet<(String, Version)> = HashSet::new();
    let mut license_findings = Vec::new();
    let mut license_changes = Vec::new();
    let mut refreshed_crates: HashSet<String> = HashSet::new();
    let mut auto_offline_refreshed = false;
    let refresh_client = refresh_client.as_ref().unwrap_or(&client);

    for package in &lock_graph.packages {
        match package.source {
            DepSourceKind::Registry => {
                let Some(result) = metadata.get(&package.name).cloned() else {
                    push_skipped(
                        &mut skipped,
                        &mut skipped_seen,
                        "METADATA",
                        &package.name,
                        Some(&package.version),
                        "metadata not requested".to_string(),
                    );
                    continue;
                };
                let result = if let MetadataResult::Found(info) = &result
                    && !info
                        .versions
                        .iter()
                        .any(|version| version.version == package.version)
                    && !options.offline
                    && refreshed_crates.insert(package.name.clone())
                {
                    let refreshed = refresh_client.refresh_metadata(&package.name);
                    metadata.insert(package.name.clone(), refreshed.clone());
                    if offline {
                        auto_offline_refreshed = true;
                    }
                    refreshed
                } else {
                    result
                };
                match &result {
                    MetadataResult::Found(info) => {
                        if let Some(version_info) = info
                            .versions
                            .iter()
                            .find(|version| version.version == package.version)
                        {
                            if version_info.yanked
                                && yanked_seen
                                    .insert((package.name.clone(), package.version.clone()))
                            {
                                security.push(SecurityFinding {
                                    kind: SecurityKind::Yanked,
                                    id: String::new(),
                                    package: package.name.clone(),
                                    version: package.version.clone(),
                                    title: "select a non-yanked version".to_string(),
                                    patched: Vec::new(),
                                    direct: direct_names.contains(&package.name),
                                });
                            }
                            evaluate_package_license(
                                package,
                                version_info.license.as_deref(),
                                version_info.license_file.as_deref(),
                                direct_names.contains(&package.name),
                                &mut license_findings,
                            );

                            if let Some(latest) = latest_stable_target(
                                info,
                                &package.version,
                                now,
                                min_publish_age_secs,
                            ) && let Some(change) =
                                build_license_change(package, version_info, latest)
                            {
                                license_changes.push(change);
                            }
                        } else {
                            push_skipped(
                                &mut skipped,
                                &mut skipped_seen,
                                "LICENSE",
                                &package.name,
                                Some(&package.version),
                                "not in registry metadata".to_string(),
                            );
                        }
                    }
                    other => {
                        let detail = metadata_detail(other)
                            .unwrap_or_else(|| "metadata unavailable".to_string());
                        push_skipped(
                            &mut skipped,
                            &mut skipped_seen,
                            "METADATA",
                            &package.name,
                            Some(&package.version),
                            detail,
                        );
                    }
                }
            }
            DepSourceKind::Path => continue,
            other => {
                let detail = match &package.source_detail {
                    Some(detail) => {
                        format!("no license metadata: {} source ({detail})", other.label())
                    }
                    None => format!("no license metadata: {} source", other.label()),
                };
                push_skipped(
                    &mut skipped,
                    &mut skipped_seen,
                    "LICENSE",
                    &package.name,
                    Some(&package.version),
                    detail,
                );
            }
        }
    }

    let packages_checked = metadata
        .values()
        .filter(|result| matches!(result, MetadataResult::Found(_)))
        .count();

    security.sort_by(|a, b| {
        security_kind_rank(a.kind)
            .cmp(&security_kind_rank(b.kind))
            .then(a.package.cmp(&b.package))
            .then(a.version.cmp(&b.version))
            .then(a.id.cmp(&b.id))
    });
    security.dedup();

    license_findings.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then(a.version.cmp(&b.version))
            .then(a.kind.label().cmp(b.kind.label()))
    });
    license_changes.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then(a.from_version.cmp(&b.from_version))
            .then(a.to_version.cmp(&b.to_version))
    });

    // Direct dependency update rows.
    let mut direct_rows = Vec::new();
    let mut direct_handled: HashSet<(String, Version)> = HashSet::new();
    for dependency in &manifest_info.direct {
        if dependency.source == DepSourceKind::Path {
            continue;
        }
        match dependency.source {
            DepSourceKind::Registry => {
                let Some(package) =
                    lockfile::select_direct_package(dependency, &lock_graph.packages)
                else {
                    push_skipped(
                        &mut skipped,
                        &mut skipped_seen,
                        "MISSING FROM LOCKFILE",
                        &dependency.name,
                        None,
                        "not found".to_string(),
                    );
                    continue;
                };
                direct_handled.insert((package.name.clone(), package.version.clone()));

                match metadata.get(&package.name) {
                    Some(MetadataResult::Found(info)) => {
                        let row = outdated::build_dependency_row(outdated::DependencyRequest {
                            name: &dependency.name,
                            current: &package.version,
                            requirements: &dependency.requirements,
                            members: dependency.members.clone(),
                            info,
                            now,
                            stale_days: options.stale_days,
                            min_publish_age_secs,
                            project_msrv: project_msrv.as_ref(),
                        });
                        direct_rows.push(row);
                    }
                    other => {
                        let detail = other
                            .and_then(metadata_detail)
                            .unwrap_or_else(|| "metadata not requested".to_string());
                        push_skipped(
                            &mut skipped,
                            &mut skipped_seen,
                            "METADATA",
                            &dependency.name,
                            Some(&package.version),
                            detail,
                        );
                    }
                }
            }
            other => {
                let package = lockfile::select_direct_package(dependency, &lock_graph.packages);
                if let Some(package) = package {
                    direct_handled.insert((package.name.clone(), package.version.clone()));
                }
                let version = package.map(|package| package.version.clone());
                let source_detail = dependency
                    .source_detail
                    .as_deref()
                    .map(|detail| format!(" ({detail})"))
                    .unwrap_or_default();
                let detail = match other {
                    DepSourceKind::Path => unreachable!("path dependencies are ignored"),
                    DepSourceKind::Git => {
                        format!("git dependency{source_detail}; only crates.io supported")
                    }
                    DepSourceKind::CustomRegistry => format!(
                        "custom registry dependency{source_detail}; only crates.io supported"
                    ),
                    DepSourceKind::Unknown => {
                        format!("unknown dependency source{source_detail}")
                    }
                    DepSourceKind::Registry => unreachable!(),
                };
                push_skipped(
                    &mut skipped,
                    &mut skipped_seen,
                    "SOURCE",
                    &dependency.name,
                    version.as_ref(),
                    detail,
                );
            }
        }
    }
    direct_rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.current.cmp(&b.current)));

    // Transitive dependency update rows, only with --all.
    let mut transitive_rows = Vec::new();
    if options.all {
        let mut seen = HashSet::new();
        for package in &lock_graph.packages {
            if package.source != DepSourceKind::Registry {
                continue;
            }
            let key = (package.name.clone(), package.version.clone());
            if !seen.insert(key.clone()) || direct_handled.contains(&key) {
                continue;
            }
            match metadata.get(&package.name) {
                Some(MetadataResult::Found(info)) => {
                    let row = outdated::build_dependency_row(outdated::DependencyRequest {
                        name: &package.name,
                        current: &package.version,
                        requirements: &[],
                        members: Vec::new(),
                        info,
                        now,
                        stale_days: options.stale_days,
                        min_publish_age_secs,
                        project_msrv: project_msrv.as_ref(),
                    });
                    transitive_rows.push(row);
                }
                other => {
                    let detail = other
                        .and_then(metadata_detail)
                        .unwrap_or_else(|| "metadata not requested".to_string());
                    push_skipped(
                        &mut skipped,
                        &mut skipped_seen,
                        "METADATA",
                        &package.name,
                        Some(&package.version),
                        detail,
                    );
                }
            }
        }
        transitive_rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.current.cmp(&b.current)));
    }

    // MSRV notices for every reported dependency row.
    let mut notices = Vec::new();
    for row in direct_rows.iter().chain(transitive_rows.iter()) {
        push_row_notices(row, &mut notices);
    }

    skipped.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then(a.package.cmp(&b.package))
            .then(a.version.cmp(&b.version))
            .then(a.detail.cmp(&b.detail))
    });

    Ok(CheckReport {
        manifest_path: workspace.manifest_path.clone(),
        include_transitive: options.all,
        offline: offline && !auto_offline_refreshed,
        cache_snapshot_age_secs: if auto_offline_refreshed {
            None
        } else {
            cache_snapshot_age_secs
        },
        cache_max_age_days: options.cache_max_age_days,
        stale_days: options.stale_days,
        project_msrv,
        advisory_db,
        security,
        license_findings,
        license_changes,
        direct: direct_rows,
        transitive: transitive_rows,
        notices,
        skipped,
        packages_checked,
        cache_dir,
    })
}

fn cache_ttl_secs(days: u64) -> i64 {
    if days == 0 {
        return 24 * 60 * 60;
    }
    i64::try_from(days.saturating_mul(86_400)).unwrap_or(i64::MAX)
}

fn fresh_cache_snapshot(
    cache_dir: &Path,
    crate_names: &[String],
    now: SystemTime,
    max_age_secs: i64,
) -> Option<i64> {
    let mut oldest_age = advisories::cached_database_age_secs(cache_dir, now)?;
    if oldest_age >= max_age_secs {
        return None;
    }
    for name in crate_names {
        let path = RegistryClient::cache_file_path(cache_dir, name);
        let metadata = fs::metadata(&path).ok()?;
        let modified = metadata.modified().ok()?;
        let age = time::elapsed_secs(now, modified);
        if age >= max_age_secs {
            return None;
        }
        oldest_age = oldest_age.max(age);
    }
    Some(oldest_age)
}

fn security_kind_rank(kind: SecurityKind) -> u8 {
    match kind {
        SecurityKind::Vulnerability => 0,
        SecurityKind::Unsound => 1,
        SecurityKind::Unmaintained => 2,
        SecurityKind::Notice => 3,
        SecurityKind::Yanked => 4,
    }
}

fn metadata_detail(result: &MetadataResult) -> Option<String> {
    match result {
        MetadataResult::Found(_) => None,
        MetadataResult::NotFound => Some("not found in registry".to_string()),
        MetadataResult::Unavailable(reason) => Some(reason.clone()),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_skipped(
    items: &mut Vec<SkippedItem>,
    seen: &mut HashSet<String>,
    category: &str,
    package: &str,
    version: Option<&Version>,
    detail: String,
) {
    let key = format!(
        "{category}\u{1f}{package}\u{1f}{}\u{1f}{detail}",
        version.map(ToString::to_string).unwrap_or_default()
    );
    if !seen.insert(key) {
        return;
    }
    items.push(SkippedItem {
        category: category.to_string(),
        package: package.to_string(),
        version: version.cloned(),
        detail,
    });
}

fn evaluate_package_license(
    package: &LockedPackage,
    license_expression: Option<&str>,
    license_file: Option<&str>,
    direct: bool,
    findings: &mut Vec<LicenseFinding>,
) {
    let expression = license_expression
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let license_file = license_file.map(str::trim).filter(|text| !text.is_empty());

    match expression {
        Some(expression) => {
            let evaluation = license::evaluate_license(expression);
            let kind = match evaluation.risk {
                LicenseRisk::Allowed => return,
                LicenseRisk::Restricted => LicenseFindingKind::Restricted,
                LicenseRisk::WeakCopyleft => LicenseFindingKind::WeakCopyleft,
                LicenseRisk::Invalid => LicenseFindingKind::Unrecognized,
                LicenseRisk::Missing => LicenseFindingKind::Missing,
            };
            let mut detail = match evaluation.risk {
                LicenseRisk::Restricted | LicenseRisk::WeakCopyleft => {
                    let canonical = evaluation.canonical.as_deref().unwrap_or(expression.trim());
                    if evaluation.reasons.len() == 1
                        && evaluation.reasons[0].eq_ignore_ascii_case(canonical)
                    {
                        String::new()
                    } else if evaluation.reasons.is_empty() {
                        format!(
                            "license `{expression}` classified as {}",
                            evaluation.risk.label()
                        )
                    } else {
                        evaluation.reasons.join("; ")
                    }
                }
                _ => evaluation.reasons.join("; "),
            };
            if evaluation.risk == LicenseRisk::Invalid
                && let Some(file) = license_file
            {
                detail.push_str(&format!("; also license-file `{file}`"));
            }
            findings.push(LicenseFinding {
                kind,
                package: package.name.clone(),
                version: package.version.clone(),
                license: Some(expression.to_string()),
                detail,
                direct,
            });
        }
        None => {
            if let Some(file) = license_file {
                findings.push(LicenseFinding {
                    kind: LicenseFindingKind::LicenseFile,
                    package: package.name.clone(),
                    version: package.version.clone(),
                    license: None,
                    detail: format!("only license-file `{file}`"),
                    direct,
                });
            } else {
                findings.push(LicenseFinding {
                    kind: LicenseFindingKind::Missing,
                    package: package.name.clone(),
                    version: package.version.clone(),
                    license: None,
                    detail: "no license declared".to_string(),
                    direct,
                });
            }
        }
    }
}

fn latest_stable_target<'a>(
    info: &'a CrateInfo,
    current: &Version,
    now: SystemTime,
    min_publish_age_secs: i64,
) -> Option<&'a model::VersionInfo> {
    info.versions
        .iter()
        .filter(|version| {
            !version.yanked
                && version.version.pre.is_empty()
                && version.version > *current
                && !outdated::is_within_min_publish_age(version, now, min_publish_age_secs)
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

fn clean_license(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn build_license_change(
    package: &LockedPackage,
    current: &model::VersionInfo,
    latest: &model::VersionInfo,
) -> Option<LicenseChange> {
    let from = clean_license(current.license.as_deref());
    let to = clean_license(latest.license.as_deref());
    let changed = match (from, to) {
        (Some(a), Some(b)) => license::licenses_differ(a, b),
        (None, None) => false,
        _ => true,
    };
    if !changed {
        return None;
    }

    let to_risk = match to {
        Some(expression) => license::evaluate_license(expression).risk,
        None => LicenseRisk::Missing,
    };
    // A change to a license that still permits closed-source commercial use
    // (allowed/permissive) is not a warning.
    if to_risk == LicenseRisk::Allowed {
        return None;
    }
    let latest_license_file = clean_license(latest.license_file.as_deref());
    let detail = match (from, to) {
        (Some(a), Some(b)) => format!("{a} -> {b}"),
        (None, Some(b)) => format!("(none) -> {b}"),
        (Some(a), None) => match latest_license_file {
            Some(file) => format!("{a} -> license-file `{file}`"),
            None => format!("{a} -> (none)"),
        },
        (None, None) => return None,
    };

    Some(LicenseChange {
        package: package.name.clone(),
        from_version: package.version.clone(),
        from_license: from.map(str::to_string),
        to_version: latest.version.clone(),
        to_license: to.map(str::to_string),
        to_risk,
        detail,
    })
}

fn push_row_notices(row: &DependencyRow, notices: &mut Vec<Notice>) {
    for issue in &row.msrv_issues {
        notices.push(Notice {
            kind: "MSRV".to_string(),
            package: row.name.clone(),
            version: Some(issue.dependency_version.clone()),
            detail: format!("{} > {}", issue.required, issue.project),
            tone: Tone::Yellow,
        });
    }
}

/// Detect the current toolchain version as a fallback project MSRV.
fn detect_toolchain_version() -> Option<Version> {
    let output = Command::new("rustc").arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.split_whitespace().nth(1)?;
    Version::parse(version).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};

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
        (format!("http://{addr}"), handle)
    }

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cargo-undep-check-{}-{count}-{name}",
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

    fn fixture_cache(cache: &Path) {
        write(
            &cache.join("crates/demo.json"),
            r#"{
                "versions": [
                    {
                        "num": "1.0.0",
                        "created_at": "2024-01-01T00:00:00Z",
                        "yanked": false,
                        "license": "MIT",
                        "rust_version": "1.70"
                    },
                    {
                        "num": "1.2.0",
                        "created_at": "2026-12-01T00:00:00Z",
                        "yanked": false,
                        "license": "MIT",
                        "rust_version": "1.70"
                    },
                    {
                        "num": "2.0.0",
                        "created_at": "2026-12-10T00:00:00Z",
                        "yanked": false,
                        "license": "GPL-3.0",
                        "rust_version": "1.90"
                    }
                ]
            }"#,
        );
        write(
            &cache.join("crates/transitive.json"),
            r#"{
                "versions": [
                    {
                        "num": "0.5.0",
                        "created_at": "2024-01-01T00:00:00Z",
                        "yanked": true,
                        "license": "Apache-2.0 OR MIT"
                    },
                    {
                        "num": "0.5.1",
                        "created_at": "2025-01-01T00:00:00Z",
                        "yanked": false,
                        "license": "Apache-2.0 OR MIT"
                    }
                ]
            }"#,
        );
        write(
            &cache.join("crates/transitive-stale.json"),
            r#"{
                "versions": [
                    {
                        "num": "0.1.0",
                        "created_at": "2023-01-01T00:00:00Z",
                        "yanked": false,
                        "license": "MIT"
                    }
                ]
            }"#,
        );
        write(
            &cache.join("advisory-db/crates/demo/RUSTSEC-2024-0001.md"),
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
            &cache.join("advisory-db/crates/demo/RUSTSEC-2024-0002.md"),
            r#"```toml
[advisory]
id = "RUSTSEC-2024-0002"
package = "demo"
date = "2024-01-02"
informational = "unmaintained"

[versions]
patched = []
```

# Demo unmaintained
This crate is unmaintained.
"#,
        );
    }

    fn fixture_workspace(name: &str) -> (PathBuf, PathBuf) {
        let root = temp_dir(name);
        write(
            &root.join("Cargo.toml"),
            r#"[workspace]
members = ["app"]

[workspace.package]
license = "MIT OR Apache-2.0"
rust-version = "1.70"
"#,
        );
        write(
            &root.join("app/Cargo.toml"),
            r#"[package]
name = "app"
version = "0.1.0"
license.workspace = true

[dependencies]
demo = "^1.0"
gpl-crate = "^1.0"
serde_alias = { package = "serde", version = "^1.0" }
git-dep = { git = "https://example.com/repo.git" }
local-dep = { path = "../local-dep" }
"#,
        );
        write(
            &root.join("local-dep/Cargo.toml"),
            r#"[package]
name = "local-dep"
version = "0.2.0"
license = "GPL-3.0"
"#,
        );
        write(
            &root.join("Cargo.lock"),
            r#"version = 3

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "demo",
 "git-dep",
 "gpl-crate",
 "local-dep",
 "serde",
]

[[package]]
name = "demo"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000000"

[[package]]
name = "git-dep"
version = "0.1.0"
source = "git+https://example.com/repo.git#abcdef"

[[package]]
name = "gpl-crate"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "5555555555555555555555555555555555555555555555555555555555555555"

[[package]]
name = "local-dep"
version = "0.2.0"

[[package]]
name = "serde"
version = "1.0.100"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"

[[package]]
name = "transitive"
version = "0.5.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "3333333333333333333333333333333333333333333333333333333333333333"
dependencies = [
 "transitive-stale",
]

[[package]]
name = "transitive-stale"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "4444444444444444444444444444444444444444444444444444444444444444"
"#,
        );
        let cache = root.join("cache");
        fixture_cache(&cache);
        // Provide metadata for the aliased `serde` dependency too.
        write(
            &cache.join("crates/serde.json"),
            r#"{
                "versions": [
                    {
                        "num": "1.0.100",
                        "created_at": "2026-12-01T00:00:00Z",
                        "yanked": false,
                        "license": "MIT OR Apache-2.0",
                        "rust_version": "1.56"
                    }
                ]
            }"#,
        );
        write(
            &cache.join("crates/gpl-crate.json"),
            r#"{
                "versions": [
                    {
                        "num": "1.0.0",
                        "created_at": "2026-12-01T00:00:00Z",
                        "yanked": false,
                        "license": "GPL-3.0",
                        "rust_version": "1.56"
                    }
                ]
            }"#,
        );
        (root, cache)
    }

    fn fixture_options(cache: &Path, all: bool) -> CheckOptions {
        let now = time::parse_rfc3339("2026-12-25T00:00:00Z").unwrap();
        CheckOptions {
            offline: true,
            all,
            stale_days: 365,
            min_publish_age_days: Some(outdated::DEFAULT_MIN_PUBLISH_AGE_DAYS),
            cache_dir: Some(cache.to_path_buf()),
            now: Some(now),
            ..CheckOptions::default()
        }
    }

    #[test]
    fn offline_check_reports_updates_security_licenses_and_notices() {
        let (root, cache) = fixture_workspace("offline");
        let manifest_path = root.join("Cargo.toml");
        let workspace = Workspace::load(&manifest_path).unwrap();
        let report = build_report(&workspace, &fixture_options(&cache, true)).unwrap();

        assert_eq!(report.project_msrv, Some(Version::new(1, 70, 0)));
        assert!(matches!(
            report.advisory_db,
            AdvisoryDbStatus::Loaded { .. }
        ));

        // RUSTSEC vulnerability + unmaintained + yanked locked version.
        assert!(report.security.iter().any(|finding| {
            finding.kind == SecurityKind::Vulnerability
                && finding.id == "RUSTSEC-2024-0001"
                && finding.direct
        }));
        assert!(report.security.iter().any(|finding| {
            finding.kind == SecurityKind::Unmaintained && finding.id == "RUSTSEC-2024-0002"
        }));
        assert!(report.security.iter().any(|finding| {
            finding.kind == SecurityKind::Yanked
                && finding.package == "transitive"
                && finding.version == Version::new(0, 5, 0)
        }));

        // Direct row: compatible 1.2.0, breaking 2.0.0 with a license change.
        let demo = report.direct.iter().find(|row| row.name == "demo").unwrap();
        assert_eq!(demo.status, model::UpdateStatus::CompatibleUpdate);
        assert_eq!(demo.latest_compatible, Some(Version::new(1, 2, 0)));
        assert_eq!(demo.latest_overall, Some(Version::new(2, 0, 0)));
        assert!(demo.current_stale);
        assert!(!demo.latest_stale);
        assert_eq!(demo.current_age_days, Some(1089));

        let serde_row = report
            .direct
            .iter()
            .find(|row| row.name == "serde")
            .unwrap();
        assert_eq!(serde_row.status, model::UpdateStatus::UpToDate);
        assert_eq!(serde_row.members, vec!["app"]);
        assert_eq!(serde_row.current_age_days, Some(24));
        assert!(!serde_row.current_stale);

        let gpl_row = report
            .direct
            .iter()
            .find(|row| row.name == "gpl-crate")
            .unwrap();
        assert_eq!(gpl_row.status, model::UpdateStatus::UpToDate);

        // Locked restricted license and a license change to the next stable release.
        assert!(report.license_findings.iter().any(|finding| {
            finding.kind == LicenseFindingKind::Restricted
                && finding.package == "gpl-crate"
                && finding.version == Version::new(1, 0, 0)
                && finding.direct
        }));
        assert!(
            report
                .license_findings
                .iter()
                .all(|finding| { finding.package != "demo" })
        );
        assert!(report.license_changes.iter().any(|change| {
            change.package == "demo"
                && change.to_version == Version::new(2, 0, 0)
                && change.to_risk == LicenseRisk::Restricted
        }));

        // MSRV on the 2.0.0 update and skipped sources.
        assert!(report.notices.iter().any(|notice| {
            notice.kind == "MSRV" && notice.package == "demo" && notice.detail == "1.90.0 > 1.70.0"
        }));
        assert!(
            report
                .skipped
                .iter()
                .any(|item| { item.category == "SOURCE" && item.package == "git-dep" })
        );
        // Path-source crates (including local package licenses) are ignored.
        assert!(
            report
                .skipped
                .iter()
                .all(|item| item.package != "local-dep" && item.package != "app")
        );
        assert!(
            report
                .direct
                .iter()
                .all(|row| row.name != "local-dep" && row.name != "app")
        );
        assert!(
            report
                .license_findings
                .iter()
                .all(|finding| finding.package != "local-dep" && finding.package != "app")
        );
        assert!(
            report
                .security
                .iter()
                .all(|finding| finding.package != "local-dep" && finding.package != "app")
        );

        // --all transitive rows.
        assert!(report.transitive.iter().any(|row| {
            row.name == "transitive"
                && row.current_yanked
                && row.status_tone() == Tone::RedBold
                && row.latest_compatible == Some(Version::new(0, 5, 1))
        }));
        assert!(report.transitive.iter().any(|row| {
            row.name == "transitive-stale" && row.current_stale && row.latest_stale
        }));
    }

    #[test]
    fn missing_locked_version_triggers_one_metadata_refresh() {
        let root = temp_dir("refresh-locked");
        let now = SystemTime::now();
        write(
            &root.join("Cargo.toml"),
            r#"[workspace]
members = ["app"]
"#,
        );
        write(
            &root.join("app/Cargo.toml"),
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
demo = "^1.1"
"#,
        );
        write(
            &root.join("Cargo.lock"),
            r#"version = 3

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "demo",
]

[[package]]
name = "demo"
version = "1.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"
"#,
        );
        let cache = root.join("cache");
        write(
            &cache.join("crates/demo.json"),
            r#"{"versions":[{"num":"1.0.0","created_at":"2024-01-01T00:00:00Z","yanked":false,"license":"MIT"}]}"#,
        );
        fs::create_dir_all(cache.join("advisory-db/crates")).unwrap();
        write(
            &cache.join("advisory-db/.cargo-undep-updated"),
            &time::unix_seconds(now).unwrap().to_string(),
        );

        let body = r#"{"versions":[
            {"num":"1.0.0","created_at":"2024-01-01T00:00:00Z","yanked":false,"license":"MIT"},
            {"num":"1.1.0","created_at":"2024-06-01T00:00:00Z","yanked":false,"license":"GPL-3.0"}
        ]}"#;
        let (base_url, server) = serve_once(body);
        write(
            &root.join(".cargo/config.toml"),
            &format!(
                r#"[source.crates-io]
replace-with = "local"
[source.local]
registry = "{base_url}"
"#
            ),
        );

        let workspace = Workspace::load(&root.join("Cargo.toml")).unwrap();
        let options = CheckOptions {
            offline: false,
            min_publish_age_days: Some(0),
            cache_dir: Some(cache),
            now: Some(now),
            ..CheckOptions::default()
        };
        let report = build_report(&workspace, &options).unwrap();
        server.join().unwrap();

        assert!(!report.skipped.iter().any(|item| {
            item.category == "LICENSE"
                && item.package == "demo"
                && item.detail == "not in registry metadata"
        }));
        assert!(report.license_findings.iter().any(|finding| {
            finding.package == "demo"
                && finding.version == Version::new(1, 1, 0)
                && finding.kind == LicenseFindingKind::Restricted
        }));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn default_scope_omits_transitive_rows_but_keeps_graph_findings() {
        let (root, cache) = fixture_workspace("direct-only");
        let workspace = Workspace::load(&root.join("Cargo.toml")).unwrap();
        let report = build_report(&workspace, &fixture_options(&cache, false)).unwrap();
        assert!(report.transitive.is_empty());
        assert!(!report.include_transitive);
        // Security findings, locked license findings, and license changes still
        // cover the whole graph even when transitive update rows are hidden.
        assert!(report.security.iter().any(|finding| {
            finding.kind == SecurityKind::Yanked && finding.package == "transitive"
        }));
        assert!(report.license_findings.iter().any(|finding| {
            finding.kind == LicenseFindingKind::Restricted && finding.package == "gpl-crate"
        }));
        assert!(report.license_changes.iter().any(|change| {
            change.package == "demo" && change.to_version == Version::new(2, 0, 0)
        }));
    }

    #[test]
    fn check_is_read_only_and_renders_both_formats() {
        let (root, cache) = fixture_workspace("readonly");
        let manifest_path = root.join("Cargo.toml");
        let lock_path = root.join("Cargo.lock");
        let manifest_before = fs::read(&manifest_path).unwrap();
        let lock_before = fs::read(&lock_path).unwrap();
        let app_manifest = root.join("app/Cargo.toml");
        let app_before = fs::read(&app_manifest).unwrap();

        let workspace = Workspace::load(&manifest_path).unwrap();
        let options = fixture_options(&cache, true);

        let report = build_report(&workspace, &options).unwrap();
        let text = report::render(
            &report,
            &report::RenderOptions {
                table: false,
                use_color: false,
                verbose: true,
            },
        );
        assert!(!text.contains('\x1b'));
        // Quiet rows (fresh, locked == latest) are omitted from both formats.
        assert!(text.contains("Direct dependencies (1)"));
        assert!(text.contains("Transitive dependencies (2)"));
        assert!(text.contains("members: app"));

        let table = report::render(
            &build_report(&workspace, &options).unwrap(),
            &report::RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        assert!(table.contains("Crate"));
        assert!(table.contains("Version"));
        assert!(table.contains("Warning"));
        assert!(!table.contains("Kind"));
        assert!(!table.contains('\x1b'));
        assert!(table.contains("[UNMAINTAINED] RUSTSEC-2024-0002: direct"));
        assert!(!table.contains("Demo unmaintained"));
        assert!(text.contains("[UNMAINTAINED] [RUSTSEC-2024-0002](https://rustsec.org/advisories/RUSTSEC-2024-0002.html) demo 1.0.0: direct"));
        assert!(!text.contains("Demo unmaintained"));
        assert!(text.contains(
            "      Run `cargo tree --target all -i transitive` to find the reverse dependency chain.\n"
        ));
        assert!(text.contains(
            "      Run `cargo tree --target all -i transitive-stale` to find the reverse dependency chain.\n"
        ));
        assert!(!text.contains("-i <crate>"));
        assert!(!text.contains("transitive findings ("));
        assert!(!table.contains("cargo tree"));

        assert_eq!(fs::read(&manifest_path).unwrap(), manifest_before);
        assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
        assert_eq!(fs::read(&app_manifest).unwrap(), app_before);
    }

    #[test]
    fn missing_advisory_database_offline_is_reported_not_fatal() {
        let (root, _cache) = fixture_workspace("no-db");
        let empty_cache = temp_dir("empty-cache");
        let workspace = Workspace::load(&root.join("Cargo.toml")).unwrap();
        let report = build_report(&workspace, &fixture_options(&empty_cache, false)).unwrap();
        assert!(matches!(
            report.advisory_db,
            AdvisoryDbStatus::Unavailable(_)
        ));
        assert!(
            report
                .skipped
                .iter()
                .any(|item| { item.category == "ADVISORY DB" && item.detail.contains("offline") })
        );
        assert!(report.direct.is_empty());
        // Metadata cache is empty, so every direct crates.io dependency degrades to skipped.
        assert!(
            report
                .skipped
                .iter()
                .any(|item| { item.category == "METADATA" && item.package == "demo" })
        );
    }

    #[test]
    fn license_change_to_allowed_license_is_not_reported() {
        let package = LockedPackage {
            name: "demo".to_string(),
            version: Version::new(0, 2, 2),
            source: DepSourceKind::Registry,
            source_detail: None,
        };
        let current = manifest::test_version("0.2.2", Some("GPL-3.0"), None);
        let allowed_latest = manifest::test_version("0.3.2", Some("MIT OR Apache-2.0"), None);
        assert!(build_license_change(&package, &current, &allowed_latest).is_none());

        let current_allowed = manifest::test_version("0.2.2", Some("MIT"), None);
        let restricted_latest = manifest::test_version("0.3.2", Some("GPL-3.0"), None);
        let change = build_license_change(&package, &current_allowed, &restricted_latest).unwrap();
        assert_eq!(change.to_risk, LicenseRisk::Restricted);
    }

    fn two_days_later(base: SystemTime) -> SystemTime {
        base + Duration::from_secs(2 * 86_400)
    }

    #[test]
    fn fresh_stable_release_is_ignored_for_license_changes() {
        let now = time::parse_rfc3339("2026-12-25T00:00:00Z").unwrap();
        let mut fresh = manifest::test_version("2.0.0", Some("GPL-3.0"), None);
        fresh.created_at = Some(now);
        let current = manifest::test_version("1.0.0", Some("MIT"), None);
        let info = CrateInfo {
            versions: vec![current, fresh],
        };
        assert!(latest_stable_target(&info, &Version::new(1, 0, 0), now, 3 * 86_400).is_none());
        // With the cooldown disabled the fresh breaking release is visible.
        assert!(latest_stable_target(&info, &Version::new(1, 0, 0), now, 0).is_some());
    }

    #[test]
    fn default_options_use_365_day_threshold_and_7_day_cache_window() {
        let options = CheckOptions::default();
        assert_eq!(options.stale_days, 365);
        assert_eq!(options.min_publish_age_days, None);
        assert_eq!(options.cache_max_age_days, 7);
    }

    #[test]
    fn fresh_complete_cache_switches_to_offline_and_reports_data_age() {
        let (root, cache) = fixture_workspace("auto-offline");
        let base = SystemTime::now();
        write(
            &cache.join("advisory-db/.cargo-undep-updated"),
            &time::unix_seconds(base).unwrap().to_string(),
        );
        let workspace = Workspace::load(&root.join("Cargo.toml")).unwrap();
        let mut options = fixture_options(&cache, true);
        options.offline = false;
        options.cache_max_age_days = 7;
        options.now = Some(two_days_later(base));

        let report = build_report(&workspace, &options).unwrap();
        assert!(report.offline);
        let age = report.cache_snapshot_age_secs.unwrap();
        assert!(
            (2 * 86_400 - 5..=2 * 86_400 + 5).contains(&age),
            "unexpected cache age: {age}"
        );
        assert!(matches!(
            report.advisory_db,
            AdvisoryDbStatus::Loaded {
                refreshed: false,
                ..
            }
        ));
        assert!(
            !report
                .skipped
                .iter()
                .any(|item| item.category == "METADATA")
        );

        let text = report::render(
            &report,
            &report::RenderOptions {
                table: false,
                use_color: false,
                verbose: false,
            },
        );
        assert!(text.contains("Mode: offline (fresh cache)"));
        assert!(text.contains("Data: cached 2 days ago"));
        assert!(text.contains("auto offline (< 7 days)"));
    }

    #[test]
    fn cache_snapshot_requires_complete_and_recent_entries() {
        let (root, cache) = fixture_workspace("snapshot");
        let base = SystemTime::now();
        write(
            &cache.join("advisory-db/.cargo-undep-updated"),
            &time::unix_seconds(base).unwrap().to_string(),
        );
        let names = vec![
            "demo".to_string(),
            "gpl-crate".to_string(),
            "serde".to_string(),
            "transitive".to_string(),
            "transitive-stale".to_string(),
        ];
        let now = two_days_later(base);
        let age = fresh_cache_snapshot(&cache, &names, now, 7 * 86_400).unwrap();
        assert!(age >= 2 * 86_400 - 5, "unexpected age: {age}");
        assert!(fresh_cache_snapshot(&cache, &names, now, 86_400).is_none());
        assert!(fresh_cache_snapshot(&cache, &["missing".to_string()], now, 7 * 86_400).is_none());
        let _ = root;
    }
}
