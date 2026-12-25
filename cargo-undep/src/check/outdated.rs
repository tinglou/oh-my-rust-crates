//! Semver classification, staleness, yanked-version, and MSRV checks.

use chrono::{DateTime, Utc};
use semver::{Version, VersionReq};

use super::manifest::parse_rust_version;
use super::model::{CrateInfo, DependencyRow, MsrvIssue, UpdateStatus, VersionInfo};

/// Result of comparing a locked version with the published versions of a crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateAnalysis {
    /// Primary update classification.
    pub status: UpdateStatus,
    /// Highest stable, non-yanked version compatible with the locked version.
    pub latest_compatible: Option<Version>,
    /// Highest stable, non-yanked version overall.
    pub latest_stable: Option<Version>,
    /// Highest non-yanked version overall, including prereleases.
    pub latest_overall: Option<Version>,
    /// Whether the locked version is yanked.
    pub current_yanked: bool,
    /// Set when only a newer prerelease exists.
    pub prerelease_only: Option<Version>,
    /// Newest breaking version, when one exists.
    pub breaking_target: Option<Version>,
}

/// Cargo-compatible semver check relative to the locked version.
///
/// Versions with a non-zero major are compatible within the same major;
/// `0.x.y` versions within the same minor; `0.0.x` versions only with the same
/// patch. Prerelease tags are ignored here because only stable versions are
/// considered as update targets.
pub fn semver_compatible(current: &Version, candidate: &Version) -> bool {
    if current.major > 0 {
        candidate.major == current.major
    } else if current.minor > 0 {
        candidate.major == 0 && candidate.minor == current.minor
    } else {
        candidate.major == 0 && candidate.minor == 0 && candidate.patch == current.patch
    }
}

/// Compare a locked version against all published versions of a crate.
pub fn analyze_update(
    info: &CrateInfo,
    current: &Version,
    requirements: &[String],
) -> UpdateAnalysis {
    let non_yanked: Vec<&VersionInfo> = info
        .versions
        .iter()
        .filter(|version| !version.yanked)
        .collect();

    let latest_overall = non_yanked
        .iter()
        .map(|version| &version.version)
        .max()
        .cloned();

    let stable: Vec<&VersionInfo> = non_yanked
        .iter()
        .copied()
        .filter(|version| version.version.pre.is_empty())
        .collect();

    let latest_stable = stable.iter().map(|version| &version.version).max().cloned();

    let latest_compatible = stable
        .iter()
        .filter(|version| semver_compatible(current, &version.version))
        .map(|version| version.version.clone())
        .max();

    let current_yanked = info
        .versions
        .iter()
        .find(|version| version.version == *current)
        .is_some_and(|version| version.yanked);

    let parsed_requirements: Vec<VersionReq> = requirements
        .iter()
        .filter_map(|requirement| VersionReq::parse(requirement).ok())
        .collect();

    let has_compatible_newer = latest_compatible
        .as_ref()
        .is_some_and(|version| version > current);

    let requirement_allows = parsed_requirements.is_empty()
        || latest_compatible.as_ref().is_some_and(|version| {
            parsed_requirements
                .iter()
                .all(|requirement| requirement.matches(version))
        });

    let breaking_target = latest_stable
        .clone()
        .filter(|version| version > current && !semver_compatible(current, version));

    let status = if has_compatible_newer {
        if requirement_allows {
            UpdateStatus::CompatibleUpdate
        } else {
            UpdateStatus::RequirementUpdate
        }
    } else if breaking_target.is_some() {
        UpdateStatus::BreakingUpdate
    } else {
        UpdateStatus::UpToDate
    };

    let prerelease_only = latest_overall.clone().filter(|version| {
        !version.pre.is_empty()
            && version > current
            && latest_stable
                .as_ref()
                .is_none_or(|stable| stable <= current)
    });

    UpdateAnalysis {
        status,
        latest_compatible,
        latest_stable,
        latest_overall,
        current_yanked,
        prerelease_only,
        breaking_target,
    }
}

/// Default number of days a release must have been published before it is
/// considered an update target. Mirrors Cargo 1.100's `min-publish-age`
/// (dependency cooldown) concept and the corresponding CLI option.
pub const DEFAULT_MIN_PUBLISH_AGE_DAYS: u64 = 3;

fn age_days(created_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<i64> {
    created_at.map(|created| (now - created).num_days().max(0))
}

/// Whether a published version is younger than `min_publish_age_secs`, and
/// therefore ignored as an update target. Versions with unknown publication
/// times are never ignored.
pub(crate) fn is_within_min_publish_age(
    version: &VersionInfo,
    now: DateTime<Utc>,
    min_publish_age_secs: i64,
) -> bool {
    if min_publish_age_secs <= 0 {
        return false;
    }
    version
        .created_at
        .is_some_and(|created| (now - created).num_seconds().max(0) < min_publish_age_secs)
}

/// Drop versions newer than the locked version that are younger than the
/// configured minimum publish age. The locked version itself is kept so
/// yanked/staleness checks still work.
fn filter_recent_versions(
    info: &CrateInfo,
    current: &Version,
    now: DateTime<Utc>,
    min_publish_age_secs: i64,
) -> CrateInfo {
    if min_publish_age_secs <= 0 {
        return info.clone();
    }
    CrateInfo {
        versions: info
            .versions
            .iter()
            .filter(|version| {
                version.version <= *current
                    || !is_within_min_publish_age(version, now, min_publish_age_secs)
            })
            .cloned()
            .collect(),
    }
}

/// Inputs needed to build one dependency report row.
pub struct DependencyRequest<'a> {
    /// Dependency name.
    pub name: &'a str,
    /// Locked version.
    pub current: &'a Version,
    /// Declared version requirements across workspace members.
    pub requirements: &'a [String],
    /// Workspace members that declare the dependency.
    pub members: Vec<String>,
    /// Registry metadata for the crate.
    pub info: &'a CrateInfo,
    /// Current time used for age and staleness checks.
    pub now: DateTime<Utc>,
    /// Number of days after which a release is considered stale.
    pub stale_days: u64,
    /// Ignore updates published fewer than this many seconds ago.
    pub min_publish_age_secs: i64,
    /// Workspace MSRV, when declared.
    pub project_msrv: Option<&'a Version>,
}

/// Build a report row, including ages, staleness, notes, and MSRV issues.
pub fn build_dependency_row(request: DependencyRequest<'_>) -> DependencyRow {
    let DependencyRequest {
        name,
        current,
        requirements,
        members,
        info,
        now,
        stale_days,
        min_publish_age_secs,
        project_msrv,
    } = request;
    let analysis = analyze_update(
        &filter_recent_versions(info, current, now, min_publish_age_secs),
        current,
        requirements,
    );
    let current_info = info
        .versions
        .iter()
        .find(|version| version.version == *current);
    let latest_info = analysis.latest_overall.as_ref().and_then(|latest| {
        info.versions
            .iter()
            .find(|version| version.version == *latest)
    });
    let latest_compatible_info = analysis.latest_compatible.as_ref().and_then(|compatible| {
        info.versions
            .iter()
            .find(|version| version.version == *compatible)
    });

    let current_age_days = age_days(current_info.and_then(|version| version.created_at), now);
    let latest_compatible_age_days = age_days(
        latest_compatible_info.and_then(|version| version.created_at),
        now,
    );
    let latest_age_days = age_days(latest_info.and_then(|version| version.created_at), now);

    let current_stale = current_age_days.is_some_and(|age| age as u64 > stale_days);
    let latest_stale = latest_age_days.is_some_and(|age| age as u64 > stale_days);

    let requirement = (!requirements.is_empty()).then(|| requirements.join(", "));
    let mut notes = Vec::new();

    if current_info.is_none() {
        notes.push("not in registry metadata".to_string());
    }
    if analysis.current_yanked {
        notes.push("locked version is yanked".to_string());
    }
    if analysis.status == UpdateStatus::RequirementUpdate
        && let Some(compatible) = &analysis.latest_compatible
    {
        notes.push(format!(
            "current requirement does not allow {compatible}; adjust the requirement to upgrade"
        ));
    }
    if let Some(breaking) = &analysis.breaking_target {
        if analysis.status == UpdateStatus::CompatibleUpdate
            || analysis.status == UpdateStatus::RequirementUpdate
        {
            notes.push(format!("breaking update available: {breaking}"));
        } else {
            notes.push(format!(
                "semver-incompatible update: {current} -> {breaking}"
            ));
        }
    }
    if current_age_days.is_none() {
        notes.push("locked version age is unknown".to_string());
    }

    let mut msrv_issues = Vec::new();
    if let Some(project) = project_msrv {
        let mut checked: Vec<&Version> = Vec::new();
        if let Some(current_info) = current_info {
            checked.push(&current_info.version);
            if let Some(required) = current_info
                .rust_version
                .as_deref()
                .and_then(parse_rust_version)
                && required > *project
            {
                msrv_issues.push(MsrvIssue {
                    dependency_version: current_info.version.clone(),
                    required,
                    project: project.clone(),
                    current: true,
                });
            }
        }

        let mut candidates: Vec<&VersionInfo> = Vec::new();
        if let Some(compatible) = &analysis.latest_compatible
            && compatible > current
            && let Some(entry) = info
                .versions
                .iter()
                .find(|version| version.version == *compatible && !version.yanked)
        {
            candidates.push(entry);
        }
        if let Some(stable) = &analysis.latest_stable
            && stable > current
            && Some(stable) != analysis.latest_compatible.as_ref()
            && let Some(entry) = info
                .versions
                .iter()
                .find(|version| version.version == *stable && !version.yanked)
        {
            candidates.push(entry);
        }
        for candidate in candidates {
            if checked.contains(&&candidate.version) {
                continue;
            }
            checked.push(&candidate.version);
            if let Some(required) = candidate
                .rust_version
                .as_deref()
                .and_then(parse_rust_version)
                && required > *project
            {
                msrv_issues.push(MsrvIssue {
                    dependency_version: candidate.version.clone(),
                    required,
                    project: project.clone(),
                    current: false,
                });
            }
        }
        msrv_issues.sort_by(|a, b| a.dependency_version.cmp(&b.dependency_version));
    }

    DependencyRow {
        name: name.to_string(),
        current: current.clone(),
        requirement,
        members,
        status: analysis.status,
        latest_compatible: analysis.latest_compatible,
        latest_overall: analysis.latest_overall,
        current_age_days,
        latest_compatible_age_days,
        latest_age_days,
        current_stale,
        latest_stale,
        current_yanked: analysis.current_yanked,
        prerelease_only: analysis.prerelease_only,
        msrv_issues,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn version(
        text: &str,
        yanked: bool,
        created: Option<DateTime<Utc>>,
        license: Option<&str>,
        rust: Option<&str>,
    ) -> VersionInfo {
        VersionInfo {
            version: Version::parse(text).unwrap(),
            created_at: created,
            yanked,
            license: license.map(str::to_string),
            license_file: None,
            rust_version: rust.map(str::to_string),
        }
    }

    fn info(versions: Vec<VersionInfo>) -> CrateInfo {
        CrateInfo { versions }
    }

    fn current(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn classifies_one_dot_x_updates_and_requirements() {
        let crate_info = info(vec![
            version("1.2.0", false, None, None, None),
            version("1.5.0", false, None, None, None),
            version("2.0.0", false, None, None, None),
        ]);

        let analysis = analyze_update(&crate_info, &current("1.2.0"), &["^1.2".into()]);
        assert_eq!(analysis.status, UpdateStatus::CompatibleUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("1.5.0")));
        assert_eq!(analysis.latest_overall, Some(current("2.0.0")));
        assert_eq!(analysis.breaking_target, Some(current("2.0.0")));

        let analysis = analyze_update(&crate_info, &current("1.2.0"), &["=1.2.0".into()]);
        assert_eq!(analysis.status, UpdateStatus::RequirementUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("1.5.0")));
    }

    #[test]
    fn classifies_zero_dot_x_and_zero_dot_zero_x() {
        let crate_info = info(vec![
            version("0.2.0", false, None, None, None),
            version("0.2.5", false, None, None, None),
            version("0.3.0", false, None, None, None),
        ]);
        let analysis = analyze_update(&crate_info, &current("0.2.0"), &["0.2".into()]);
        assert_eq!(analysis.status, UpdateStatus::CompatibleUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("0.2.5")));
        assert_eq!(analysis.breaking_target, Some(current("0.3.0")));

        let crate_info = info(vec![
            version("0.0.3", false, None, None, None),
            version("0.0.4", false, None, None, None),
        ]);
        let analysis = analyze_update(&crate_info, &current("0.0.3"), &["0.0.3".into()]);
        assert_eq!(analysis.status, UpdateStatus::BreakingUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("0.0.3")));
        assert_eq!(analysis.breaking_target, Some(current("0.0.4")));
    }

    #[test]
    fn ignores_prereleases_as_stable_targets_and_detects_prerelease_only() {
        let crate_info = info(vec![
            version("1.0.0", false, None, None, None),
            version("1.1.0-beta.1", false, None, None, None),
            version("2.0.0", false, None, None, None),
        ]);
        let analysis = analyze_update(&crate_info, &current("1.0.0"), &["1".into()]);
        assert_eq!(analysis.status, UpdateStatus::BreakingUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("1.0.0")));
        assert_eq!(analysis.latest_stable, Some(current("2.0.0")));
        assert_eq!(analysis.latest_overall, Some(current("2.0.0")));
        assert_eq!(analysis.prerelease_only, None);

        let crate_info = info(vec![
            version("1.0.0", false, None, None, None),
            version("1.1.0-beta.1", false, None, None, None),
        ]);
        let analysis = analyze_update(&crate_info, &current("1.0.0"), &["1".into()]);
        assert_eq!(analysis.status, UpdateStatus::UpToDate);
        assert_eq!(analysis.latest_stable, Some(current("1.0.0")));
        assert_eq!(analysis.latest_overall, Some(current("1.1.0-beta.1")));
        assert_eq!(analysis.prerelease_only, Some(current("1.1.0-beta.1")));

        let crate_info = info(vec![
            version("1.0.0", false, None, None, None),
            version("1.0.1", false, None, None, None),
            version("1.1.0-beta.1", false, None, None, None),
        ]);
        let analysis = analyze_update(&crate_info, &current("1.0.0"), &["1".into()]);
        assert_eq!(analysis.status, UpdateStatus::CompatibleUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("1.0.1")));
        assert_eq!(analysis.prerelease_only, None);
    }

    #[test]
    fn excludes_yanked_targets_and_reports_yanked_current() {
        let crate_info = info(vec![
            version("1.0.0", true, None, None, None),
            version("1.0.1", false, None, None, None),
            version("1.0.2", true, None, None, None),
        ]);
        let analysis = analyze_update(&crate_info, &current("1.0.0"), &["1".into()]);
        assert_eq!(analysis.status, UpdateStatus::CompatibleUpdate);
        assert_eq!(analysis.latest_compatible, Some(current("1.0.1")));
        assert_eq!(analysis.latest_overall, Some(current("1.0.1")));
        assert!(analysis.current_yanked);
    }

    #[test]
    fn computes_age_staleness_and_msrv() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();
        let old = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let recent = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        let crate_info = info(vec![
            version("1.0.0", false, Some(old), Some("MIT"), Some("1.80")),
            version("1.2.0", false, Some(recent), Some("MIT"), Some("1.90")),
        ]);
        let project_msrv = Version::new(1, 75, 0);
        let row = build_dependency_row(DependencyRequest {
            name: "demo",
            current: &current("1.0.0"),
            requirements: &["^1.0".to_string()],
            members: vec!["app".to_string()],
            info: &crate_info,
            now,
            stale_days: 365,
            min_publish_age_secs: 3 * 86_400,
            project_msrv: Some(&project_msrv),
        });
        assert_eq!(row.status, UpdateStatus::CompatibleUpdate);
        assert!(row.current_stale);
        assert!(!row.latest_stale);
        assert!(row.current_age_days.unwrap() > 1000);
        assert_eq!(row.latest_compatible_age_days, Some(24));
        assert_eq!(row.latest_age_days, Some(24));
        assert_eq!(row.msrv_issues.len(), 2);
        assert!(row.msrv_issues.iter().any(|issue| issue.current));
        assert!(row.msrv_issues.iter().any(|issue| !issue.current));

        let stale_latest = info(vec![
            version("1.0.0", false, Some(old), Some("MIT"), None),
            version("1.0.1", false, Some(old), Some("MIT"), None),
        ]);
        let row = build_dependency_row(DependencyRequest {
            name: "demo",
            current: &current("1.0.0"),
            requirements: &["1".to_string()],
            members: Vec::new(),
            info: &stale_latest,
            now,
            stale_days: 365,
            min_publish_age_secs: 3 * 86_400,
            project_msrv: None,
        });
        assert!(row.current_stale);
        assert!(row.latest_stale);
        assert!(
            !row.notes
                .iter()
                .any(|note| note.contains("no new release") || note.contains("stale >"))
        );
    }

    #[test]
    fn ignores_fresh_update_targets_and_all_their_hints() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();
        let old = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let recent = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        let fresh = now;
        let project_msrv = Version::new(1, 75, 0);

        let crate_info = info(vec![
            version("1.0.0", false, Some(old), Some("MIT"), Some("1.70")),
            version("1.2.0", false, Some(recent), Some("MIT"), Some("1.70")),
            version("2.0.0", false, Some(fresh), Some("GPL-3.0"), Some("1.90")),
        ]);
        let row = build_dependency_row(DependencyRequest {
            name: "demo",
            current: &current("1.0.0"),
            requirements: &["^1.0".to_string()],
            members: Vec::new(),
            info: &crate_info,
            now,
            stale_days: 365,
            min_publish_age_secs: 3 * 86_400,
            project_msrv: Some(&project_msrv),
        });
        assert_eq!(row.status, UpdateStatus::CompatibleUpdate);
        assert_eq!(row.latest_compatible, Some(current("1.2.0")));
        assert_eq!(row.latest_overall, Some(current("1.2.0")));
        assert_eq!(row.latest_compatible_age_days, Some(24));
        assert_eq!(row.latest_age_days, Some(24));
        assert!(
            row.msrv_issues
                .iter()
                .all(|issue| issue.dependency_version != current("2.0.0"))
        );

        // A fresh compatible or breaking release alone produces no update row.
        let only_fresh_breaking = info(vec![
            version("1.0.0", false, Some(old), Some("MIT"), None),
            version("2.0.0", false, Some(fresh), Some("MIT"), None),
        ]);
        let row = build_dependency_row(DependencyRequest {
            name: "demo",
            current: &current("1.0.0"),
            requirements: &["1".to_string()],
            members: Vec::new(),
            info: &only_fresh_breaking,
            now,
            stale_days: 365,
            min_publish_age_secs: 3 * 86_400,
            project_msrv: None,
        });
        assert_eq!(row.status, UpdateStatus::UpToDate);
        assert_eq!(row.latest_overall, Some(current("1.0.0")));
        assert_eq!(row.latest_compatible, Some(current("1.0.0")));
    }

    #[test]
    fn min_publish_age_is_configurable_and_strict() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();
        let old = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let two_days = Utc.with_ymd_and_hms(2026, 12, 23, 0, 0, 0).unwrap();
        let three_days = Utc.with_ymd_and_hms(2026, 12, 22, 0, 0, 0).unwrap();
        let crate_info = info(vec![
            version("1.0.0", false, Some(old), Some("MIT"), None),
            version("1.1.0", false, Some(two_days), Some("MIT"), None),
            version("1.2.0", false, Some(three_days), Some("MIT"), None),
        ]);
        let row_for = |min_publish_age_secs| {
            build_dependency_row(DependencyRequest {
                name: "demo",
                current: &current("1.0.0"),
                requirements: &["1".to_string()],
                members: Vec::new(),
                info: &crate_info,
                now,
                stale_days: 365,
                min_publish_age_secs,
                project_msrv: None,
            })
        };

        // Default threshold (3 days): 2-day-old 1.1.0 is ignored, 3-day-old
        // 1.2.0 is included because the comparison is strict (< N days).
        let row = row_for(3 * 86_400);
        assert_eq!(row.latest_overall, Some(current("1.2.0")));
        assert_eq!(row.latest_compatible, Some(current("1.2.0")));

        // 0 disables the cooldown entirely.
        assert_eq!(row_for(0).latest_overall, Some(current("1.2.0")));
        // 4 days ignores both 1.1.0 and 1.2.0.
        let row = row_for(4 * 86_400);
        assert_eq!(row.latest_overall, Some(current("1.0.0")));
        assert_eq!(row.latest_compatible, Some(current("1.0.0")));
        // Sub-day thresholds work too: 2.5 days ignores the 2-day-old 1.1.0
        // but includes the 3-day-old 1.2.0; 3.5 days ignores all newer releases.
        assert_eq!(row_for(2 * 86_400).latest_overall, Some(current("1.2.0")));
        assert_eq!(
            row_for(2 * 86_400 + 12 * 3600).latest_overall,
            Some(current("1.2.0"))
        );
        assert_eq!(
            row_for(3 * 86_400 + 12 * 3600).latest_overall,
            Some(current("1.0.0"))
        );
    }

    #[test]
    fn aligns_staleness_threshold_strictly() {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let exactly_365 = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let crate_info = info(vec![version("1.0.0", false, Some(exactly_365), None, None)]);
        let row = build_dependency_row(DependencyRequest {
            name: "demo",
            current: &current("1.0.0"),
            requirements: &[],
            members: Vec::new(),
            info: &crate_info,
            now,
            stale_days: 365,
            min_publish_age_secs: 3 * 86_400,
            project_msrv: None,
        });
        assert!(!row.current_stale);
        assert!(!row.latest_stale);
    }
}
