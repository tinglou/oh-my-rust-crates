//! Data types shared by the `check` analysis and report renderers.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use semver::Version;

/// Semantic color used by both the text and table reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Red and bold: vulnerabilities, unsound crates, restricted licenses, yanked versions.
    RedBold,
    /// Red: license changes into a restricted license.
    Red,
    /// Yellow: warnings such as unmaintained crates, weak copyleft, stale versions,
    /// breaking updates, and MSRV problems.
    Yellow,
    /// Cyan/blue: semver-compatible updates.
    Cyan,
    /// Green: up to date.
    Green,
    /// Gray: skipped, unsupported, unknown, or unavailable information.
    Gray,
    /// No styling.
    Plain,
}

/// Update classification for one locked package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    /// No newer non-yanked stable version is available.
    UpToDate,
    /// A newer semver-compatible version exists and the current requirement allows it.
    CompatibleUpdate,
    /// A newer semver-compatible version exists, but the current requirement has to be
    /// adjusted before Cargo can select it.
    RequirementUpdate,
    /// A newer version exists that is not semver-compatible with the locked version.
    BreakingUpdate,
}

/// A dependency source that cannot be checked against crates.io.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepSourceKind {
    /// The default crates.io registry.
    Registry,
    /// A custom registry, local registry, or alternate registry index.
    CustomRegistry,
    /// A local path dependency.
    Path,
    /// A git dependency.
    Git,
    /// Source could not be determined from the manifest.
    Unknown,
}

impl DepSourceKind {
    /// Short label used in notices and tables.
    pub fn label(self) -> &'static str {
        match self {
            Self::Registry => "crates.io",
            Self::CustomRegistry => "custom registry",
            Self::Path => "path",
            Self::Git => "git",
            Self::Unknown => "unknown",
        }
    }
}

/// A direct dependency declared by a workspace member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectDependency {
    /// Actual crate name, accounting for `package = "..."` aliases.
    pub name: String,
    /// Version requirements declared by members (deduplicated, in sorted order).
    pub requirements: Vec<String>,
    /// Workspace members that declare this dependency (crate names when available).
    pub members: Vec<String>,
    /// Where the dependency comes from.
    pub source: DepSourceKind,
    /// Extra source detail such as a path, git URL, or registry name.
    pub source_detail: Option<String>,
}

/// Direct dependencies and project MSRV extracted from manifests.
#[derive(Debug, Clone, Default)]
pub struct ManifestInfo {
    /// Direct dependencies across every workspace member and dependency section.
    pub direct: Vec<DirectDependency>,
    /// Project MSRV from `[workspace.package]` or the root package.
    pub msrv: Option<Version>,
}

/// One published version returned by crates.io.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    /// Published version.
    pub version: Version,
    /// Publication timestamp (`created_at`).
    pub created_at: Option<DateTime<Utc>>,
    /// Whether this version has been yanked.
    pub yanked: bool,
    /// SPDX license expression of this version.
    pub license: Option<String>,
    /// License file declared by this version, when available.
    pub license_file: Option<String>,
    /// Minimum supported Rust version (`rust_version`).
    pub rust_version: Option<String>,
}

/// Crate metadata fetched from crates.io.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CrateInfo {
    /// Every published version, in the order supplied by crates.io.
    pub versions: Vec<VersionInfo>,
}

/// Result of looking up one crate in the metadata cache/registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataResult {
    /// Metadata is available.
    Found(CrateInfo),
    /// The crate does not exist on crates.io.
    NotFound,
    /// Metadata could not be fetched or loaded.
    Unavailable(String),
}

/// An MSRV incompatibility found for a dependency version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsrvIssue {
    /// Dependency version whose `rust-version` is too new.
    pub dependency_version: Version,
    /// `rust-version` required by the dependency.
    pub required: Version,
    /// Project MSRV or current toolchain version.
    pub project: Version,
    /// Whether the issue is on the currently locked version.
    pub current: bool,
}

/// An outdated/stale row for a direct or transitive dependency.
#[derive(Debug, Clone)]
pub struct DependencyRow {
    /// Crate name.
    pub name: String,
    /// Locked version currently in `Cargo.lock`.
    pub current: Version,
    /// Requirement declared for direct dependencies.
    pub requirement: Option<String>,
    /// Workspace members declaring a direct dependency.
    pub members: Vec<String>,
    /// Update classification.
    pub status: UpdateStatus,
    /// Highest stable, non-yanked version compatible with `current`.
    pub latest_compatible: Option<Version>,
    /// Highest non-yanked version overall (including prereleases).
    pub latest_overall: Option<Version>,
    /// Age of the locked version in days.
    pub current_age_days: Option<i64>,
    /// Age of the newest compatible version in days.
    pub latest_compatible_age_days: Option<i64>,
    /// Age of the newest published version in days.
    pub latest_age_days: Option<i64>,
    /// Locked version is older than the stale threshold.
    pub current_stale: bool,
    /// Newest release is older than the stale threshold.
    pub latest_stale: bool,
    /// Locked version is yanked.
    pub current_yanked: bool,
    /// Only a prerelease is newer than the locked version; such update rows are
    /// ignored by the report.
    pub prerelease_only: Option<Version>,
    /// MSRV issues for the current and/or newest version.
    pub msrv_issues: Vec<MsrvIssue>,
    /// Human-readable notes shown in text and table output.
    pub notes: Vec<String>,
}

impl DependencyRow {
    /// Status label, preserving text information even when colors are disabled.
    pub fn status_label(&self) -> &'static str {
        if self.current_yanked {
            return match self.status {
                UpdateStatus::UpToDate => "YANKED / UP TO DATE",
                UpdateStatus::CompatibleUpdate => "YANKED / COMPATIBLE UPDATE",
                UpdateStatus::RequirementUpdate => "YANKED / REQUIREMENT UPDATE",
                UpdateStatus::BreakingUpdate => "YANKED / BREAKING UPDATE",
            };
        }
        match self.status {
            UpdateStatus::UpToDate if self.current_stale || self.latest_stale => {
                "UP TO DATE / STALE"
            }
            UpdateStatus::UpToDate => "UP TO DATE",
            UpdateStatus::CompatibleUpdate => "COMPATIBLE UPDATE",
            UpdateStatus::RequirementUpdate => "REQUIREMENT UPDATE",
            UpdateStatus::BreakingUpdate => "BREAKING UPDATE",
        }
    }

    /// Color for the status label.
    pub fn status_tone(&self) -> Tone {
        if self.current_yanked {
            return Tone::RedBold;
        }
        match self.status {
            UpdateStatus::UpToDate if self.current_stale || self.latest_stale => Tone::Yellow,
            UpdateStatus::UpToDate => Tone::Green,
            UpdateStatus::CompatibleUpdate | UpdateStatus::RequirementUpdate => Tone::Cyan,
            UpdateStatus::BreakingUpdate => Tone::Yellow,
        }
    }
}

/// Kind of security finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityKind {
    /// A RUSTSEC vulnerability advisory.
    Vulnerability,
    /// An unsound advisory.
    Unsound,
    /// An unmaintained advisory.
    Unmaintained,
    /// An informational notice advisory.
    Notice,
    /// The locked version is yanked.
    Yanked,
}

impl SecurityKind {
    /// Uppercase label retained in color-free output.
    pub fn label(self) -> &'static str {
        match self {
            Self::Vulnerability => "VULNERABILITY",
            Self::Unsound => "UNSOUND",
            Self::Unmaintained => "UNMAINTAINED",
            Self::Notice => "NOTICE",
            Self::Yanked => "YANKED",
        }
    }

    /// Color according to the shared color rules.
    pub fn tone(self) -> Tone {
        match self {
            Self::Vulnerability | Self::Unsound | Self::Yanked => Tone::RedBold,
            Self::Unmaintained => Tone::Yellow,
            Self::Notice => Tone::Gray,
        }
    }
}

/// A security finding (advisory or yanked version).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityFinding {
    /// Finding category.
    pub kind: SecurityKind,
    /// Advisory ID, or an empty string for yanked-version findings.
    pub id: String,
    /// Affected crate.
    pub package: String,
    /// Affected version.
    pub version: Version,
    /// Advisory title or short description.
    pub title: String,
    /// Patched version requirements reported by the advisory.
    pub patched: Vec<String>,
    /// Whether the crate is directly declared by the workspace.
    pub direct: bool,
}

/// License classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseRisk {
    /// Permissive or otherwise acceptable license.
    Allowed,
    /// Weak copyleft license on the watch list.
    WeakCopyleft,
    /// Strong/network copyleft or non-commercial/source-available license.
    Restricted,
    /// Expression could not be parsed as SPDX.
    Invalid,
    /// No license expression was declared.
    Missing,
}

impl LicenseRisk {
    /// Short uppercase label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Allowed => "OK",
            Self::WeakCopyleft => "WEAK COPYLEFT",
            Self::Restricted => "RESTRICTED",
            Self::Invalid => "UNRECOGNIZED SPDX",
            Self::Missing => "MISSING LICENSE",
        }
    }
}

/// Detailed result of evaluating a license expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseEvaluation {
    /// Overall risk of the expression.
    pub risk: LicenseRisk,
    /// Human-readable reasons for the risk.
    pub reasons: Vec<String>,
    /// Canonical expression used for change detection.
    pub canonical: Option<String>,
}

/// Kind of license finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseFindingKind {
    /// Restricted license expression.
    Restricted,
    /// Weak copyleft license.
    WeakCopyleft,
    /// Missing license expression.
    Missing,
    /// SPDX expression could not be parsed.
    Unrecognized,
    /// Only a `license-file` was declared; needs manual review.
    LicenseFile,
}

impl LicenseFindingKind {
    /// Uppercase label retained in color-free output.
    pub fn label(self) -> &'static str {
        match self {
            Self::Restricted => "RESTRICTED",
            Self::WeakCopyleft => "WEAK COPYLEFT",
            Self::Missing => "MISSING LICENSE",
            Self::Unrecognized => "UNRECOGNIZED SPDX",
            Self::LicenseFile => "LICENSE-FILE (MANUAL)",
        }
    }

    /// Color according to the shared rules.
    pub fn tone(self) -> Tone {
        match self {
            Self::Restricted => Tone::RedBold,
            Self::WeakCopyleft | Self::Missing | Self::Unrecognized | Self::LicenseFile => {
                Tone::Yellow
            }
        }
    }
}

/// A license issue on a locked package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseFinding {
    /// Finding category.
    pub kind: LicenseFindingKind,
    /// Crate name.
    pub package: String,
    /// Locked version.
    pub version: Version,
    /// License expression as declared.
    pub license: Option<String>,
    /// Explanation, e.g. which license triggered the finding.
    pub detail: String,
    /// Whether the crate is directly declared by the workspace.
    pub direct: bool,
}

/// A license change between the locked version and the newest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseChange {
    /// Crate name.
    pub package: String,
    /// Locked version.
    pub from_version: Version,
    /// License of the locked version.
    pub from_license: Option<String>,
    /// Newest version.
    pub to_version: Version,
    /// License of the newest version.
    pub to_license: Option<String>,
    /// Risk of the newest license.
    pub to_risk: LicenseRisk,
    /// Human-readable explanation.
    pub detail: String,
}

impl LicenseChange {
    /// Tone for the changed license: red for restricted, yellow for weak/invalid/missing.
    pub fn tone(&self) -> Tone {
        match self.to_risk {
            LicenseRisk::Restricted => Tone::Red,
            LicenseRisk::WeakCopyleft | LicenseRisk::Invalid | LicenseRisk::Missing => Tone::Yellow,
            LicenseRisk::Allowed => Tone::Cyan,
        }
    }
}

/// Informational notice that is not a security or license issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Short kind label, e.g. `MSRV`.
    pub kind: String,
    /// Affected crate.
    pub package: String,
    /// Affected version, when applicable.
    pub version: Option<Version>,
    /// Human-readable detail.
    pub detail: String,
    /// Color for the kind label and detail.
    pub tone: Tone,
}

/// A package or database that was skipped or unavailable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedItem {
    /// Short reason label.
    pub category: String,
    /// Affected crate, or `-` for database-level items.
    pub package: String,
    /// Affected version, when known.
    pub version: Option<Version>,
    /// Human-readable detail.
    pub detail: String,
}

/// Advisory database loading status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvisoryDbStatus {
    /// Database was loaded and used.
    Loaded {
        /// Directory containing the advisory database.
        path: PathBuf,
        /// Whether the database was downloaded in this run.
        refreshed: bool,
        /// Optional non-fatal warning (for example, failed refresh with stale cache).
        warning: Option<String>,
    },
    /// Database could not be loaded.
    Unavailable(String),
}

/// Complete result of a read-only check.
#[derive(Debug, Clone)]
pub struct CheckReport {
    /// Workspace root manifest path.
    pub manifest_path: PathBuf,
    /// Whether `--all` included transitive dependencies.
    pub include_transitive: bool,
    /// Whether the run was offline (explicitly or via a fresh local cache).
    pub offline: bool,
    /// Age of the cache snapshot when offline mode was selected automatically.
    pub cache_snapshot_age_secs: Option<i64>,
    /// Configured maximum cache age that allows automatic offline mode.
    pub cache_max_age_days: u64,
    /// Stale threshold in days.
    pub stale_days: u64,
    /// Project MSRV or toolchain version used for MSRV checks.
    pub project_msrv: Option<Version>,
    /// Advisory database status.
    pub advisory_db: AdvisoryDbStatus,
    /// Advisory and yanked-version findings for the entire lockfile graph.
    pub security: Vec<SecurityFinding>,
    /// License issues for the entire lockfile graph.
    pub license_findings: Vec<LicenseFinding>,
    /// License changes between locked and newest versions.
    pub license_changes: Vec<LicenseChange>,
    /// Direct dependency update/staleness rows.
    pub direct: Vec<DependencyRow>,
    /// Transitive dependency rows (only populated with `--all`).
    pub transitive: Vec<DependencyRow>,
    /// MSRV notices.
    pub notices: Vec<Notice>,
    /// Skipped packages and unavailable data sources.
    pub skipped: Vec<SkippedItem>,
    /// Number of crates.io packages examined.
    pub packages_checked: usize,
    /// Cache directory used for metadata and advisory database.
    pub cache_dir: PathBuf,
}
