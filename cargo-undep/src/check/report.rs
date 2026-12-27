//! Grouped text and `comfy-table` renderers for [`CheckReport`].
//!
//! Colors are applied only when the caller enables them (stdout is a TTY and
//! `NO_COLOR` is not set). Every status keeps a text label so color is never
//! the only carrier of information.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::IsTerminal;

use comfy_table::{Attribute, Cell, Color, ContentArrangement, LineStyle, Table, TableStyle};

use super::model::{
    AdvisoryDbStatus, CheckReport, DependencyRow, LicenseChange, LicenseFinding,
    LicenseFindingKind, LicenseRisk, SecurityFinding, SecurityKind, Tone, UpdateStatus,
};

/// Options controlling how a report is rendered.
#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    /// Render the compact table instead of grouped text.
    pub table: bool,
    /// Enable ANSI colors.
    pub use_color: bool,
    /// Add extra details such as declaring members.
    pub verbose: bool,
}

/// Decide whether colors should be emitted for stdout.
pub fn color_enabled() -> bool {
    should_use_color(
        std::io::stdout().is_terminal(),
        std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
    )
}

/// Pure color decision helper, exposed for tests.
pub fn should_use_color(is_tty: bool, no_color: bool) -> bool {
    is_tty && !no_color
}

fn ansi_code(tone: Tone) -> Option<&'static str> {
    match tone {
        Tone::RedBold => Some("\x1b[1;31m"),
        Tone::Red => Some("\x1b[31m"),
        Tone::Yellow => Some("\x1b[33m"),
        Tone::Cyan => Some("\x1b[36m"),
        Tone::Green => Some("\x1b[32m"),
        Tone::Gray => Some("\x1b[90m"),
        Tone::Plain => None,
    }
}

/// Wrap text in the ANSI style for `tone` when colors are enabled.
pub fn paint(text: &str, tone: Tone, use_color: bool) -> String {
    if !use_color {
        return text.to_string();
    }
    match ansi_code(tone) {
        Some(code) => format!("{code}{text}\x1b[0m"),
        None => text.to_string(),
    }
}

/// Render a complete report according to `options`.
pub fn render(report: &CheckReport, options: &RenderOptions) -> String {
    if options.table {
        render_table(report, options)
    } else {
        render_text(report, options)
    }
}

/// Whether the table should omit the dependency update row.
///
/// - If only a newer prerelease exists, ignore the prerelease update entirely.
/// - When the locked version is also the latest version, only report it when
///   the release is stale.
///
/// Updates younger than `--min-publish-age` are already filtered out while
/// building dependency rows, so the renderer never needs to know the threshold.
/// Findings from other sections (security, license, MSRV notices, skipped
/// data) still produce their own rows.
pub(crate) fn is_quiet_dependency_row(row: &DependencyRow) -> bool {
    if row.prerelease_only.is_some() {
        return true;
    }
    let locked_is_latest = row.latest_overall.as_ref() == Some(&row.current);
    locked_is_latest && !row.current_stale && !row.latest_stale
}

pub(crate) fn display_status_label(row: &DependencyRow) -> &'static str {
    if !row.current_yanked
        && row.status == UpdateStatus::UpToDate
        && (row.current_stale || row.latest_stale)
    {
        "STALE"
    } else {
        row.status_label()
    }
}

fn license_finding_priority(kind: LicenseFindingKind) -> u8 {
    match kind {
        LicenseFindingKind::Restricted => 0,
        LicenseFindingKind::WeakCopyleft => 1,
        LicenseFindingKind::Missing => 2,
        LicenseFindingKind::Unrecognized => 3,
        LicenseFindingKind::LicenseFile => 4,
    }
}

fn license_change_priority(risk: LicenseRisk) -> u8 {
    match risk {
        LicenseRisk::Restricted => 0,
        LicenseRisk::WeakCopyleft => 1,
        LicenseRisk::Missing => 2,
        LicenseRisk::Invalid => 3,
        LicenseRisk::Allowed => 4,
    }
}

fn days_label(days: i64) -> String {
    if days == 1 {
        "1 day".to_string()
    } else {
        format!("{days} days")
    }
}

fn age_days_label(age: Option<i64>) -> String {
    age.map(days_label).unwrap_or_else(|| "unknown".to_string())
}

pub(crate) fn dependency_info(row: &DependencyRow, verbose: bool) -> Vec<String> {
    let mut info = Vec::new();
    let current = &row.current;
    let latest_overall = row.latest_overall.as_ref();
    let latest_compatible = row.latest_compatible.as_ref();
    let newer_compatible = latest_compatible.filter(|version| *version > current);
    let newer_overall = latest_overall.filter(|version| *version > current);
    let locked_age = age_days_label(row.current_age_days);

    let same_as_latest = latest_overall == Some(current);
    if same_as_latest {
        if let Some(days) = row.latest_age_days {
            info.push(format!("latest: {}", days_label(days)));
        } else {
            info.push("latest: unknown".to_string());
        }
    } else if let Some(latest) = latest_overall {
        let latest_age = age_days_label(row.latest_age_days);
        if let (Some(compatible), Some(_)) = (newer_compatible, newer_overall)
            && compatible != latest
        {
            let compatible_age = age_days_label(row.latest_compatible_age_days);
            info.push(format!(
                "locked({locked_age}), compatible: {compatible}({compatible_age})"
            ));
            info.push(format!("overall: {latest}({latest_age})"));
        } else {
            info.push(format!(
                "locked({locked_age}); latest {latest}({latest_age})"
            ));
        }
    } else if let Some(days) = row.current_age_days {
        info.push(format!("locked({})", days_label(days)));
    }

    if verbose && !row.members.is_empty() {
        info.push(format!("members: {}", row.members.join(", ")));
    }
    // Keep only actionable metadata notes that are not already expressed by
    // the concise status/version/age fields above.
    for note in &row.notes {
        if note.contains("not in registry metadata") {
            info.push(note.clone());
        }
    }
    info
}

pub(crate) fn version_with_requirement(version: &str, requirement: Option<&str>) -> String {
    let Some(requirement) = requirement else {
        return version.to_string();
    };
    let requirement = requirement.trim();
    let exactly_matches = requirement == version
        || requirement
            .strip_prefix('=')
            .is_some_and(|exact| exact.trim() == version);
    if exactly_matches {
        version.to_string()
    } else {
        format!("{version}/{requirement}")
    }
}

pub(crate) fn table_version_label(
    crate_name: &str,
    version: &str,
    requirements: &[(String, String, String)],
) -> String {
    let requirement = requirements
        .iter()
        .find(|(name, locked, _)| name == crate_name && locked == version)
        .map(|(_, _, requirement)| requirement.as_str());
    version_with_requirement(version, requirement)
}

fn cache_age_label(age_secs: i64) -> String {
    let days = age_secs / 86_400;
    match days {
        0 => "less than 1 day ago".to_string(),
        1 => "1 day ago".to_string(),
        days => format!("{days} days ago"),
    }
}

fn context_lines(report: &CheckReport, use_color: bool) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!("Manifest: {}", report.manifest_path.display()));
    let mode = if report.cache_snapshot_age_secs.is_some() {
        "offline (fresh cache)"
    } else if report.offline {
        "offline"
    } else {
        "online"
    };
    let msrv = report
        .project_msrv
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| "unknown".to_string());
    let scope = if report.include_transitive {
        "direct + transitive"
    } else {
        "direct"
    };
    lines.push(format!(
        "Mode: {mode}; stale: {} days; MSRV: {msrv}; scope: {scope}",
        report.stale_days
    ));
    if let Some(age_secs) = report.cache_snapshot_age_secs {
        lines.push(format!(
            "Data: cached {}; auto offline (< {} days)",
            cache_age_label(age_secs),
            report.cache_max_age_days
        ));
    }

    let database_line = match &report.advisory_db {
        AdvisoryDbStatus::Loaded {
            path,
            refreshed,
            warning,
        } => {
            let refreshed = if *refreshed { " (refreshed)" } else { "" };
            let warning = warning
                .as_ref()
                .map(|text| format!("; warning: {text}"))
                .unwrap_or_default();
            format!("Advisories: {}{refreshed}{warning}", path.display())
        }
        AdvisoryDbStatus::Unavailable(reason) => {
            let text = format!("Advisories: {reason}");
            paint(&text, Tone::Gray, use_color)
        }
    };
    lines.push(database_line);
    lines.push(format!("Cache: {}", report.cache_dir.display()));
    lines.push(format!(
        "Checked {} crates.io packages; no files modified.",
        report.packages_checked
    ));
    lines
}

/// Shared wording for a security finding after its kind and advisory ID.
///
/// Unmaintained advisory titles normally repeat the crate name and the
/// `UNMAINTAINED` label (for example `` `ttf-parser` is unmaintained ``), so
/// only the direct/transitive scope is retained. Other advisory titles carry
/// substantive information and are kept.
fn scope_label(direct: bool) -> &'static str {
    if direct { "direct" } else { "transitive" }
}

pub(crate) fn security_warning_body(finding: &SecurityFinding) -> String {
    let scope = scope_label(finding.direct);
    if finding.kind == SecurityKind::Unmaintained {
        return scope.to_string();
    }
    let patched = if finding.patched.is_empty() {
        String::new()
    } else {
        format!(" (patched: {})", finding.patched.join(", "))
    };
    format!("{}{patched} [{scope}]", finding.title)
}

/// Format a RUSTSEC advisory ID as a Markdown link for text output.
pub(crate) fn rustsec_advisory_link(id: &str) -> String {
    if id.starts_with("RUSTSEC-") {
        format!("[{id}](https://rustsec.org/advisories/{id}.html)")
    } else {
        id.to_string()
    }
}

/// Wrap RUSTSEC advisory IDs in OSC 8 terminal hyperlinks.
///
/// Applied after table layout so the invisible escape sequences do not affect
/// column width calculations.
pub(crate) fn hyperlink_rustsec_ids(text: &str) -> String {
    const PREFIX: &str = "RUSTSEC-";
    let mut out = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some(pos) = remaining.find(PREFIX) {
        out.push_str(&remaining[..pos]);
        let after_prefix = &remaining[pos + PREFIX.len()..];
        let id_len = after_prefix
            .char_indices()
            .take_while(|(_, ch)| ch.is_ascii_alphanumeric() || *ch == '-')
            .map(|(idx, ch)| idx + ch.len_utf8())
            .last()
            .unwrap_or(0);
        let end = pos + PREFIX.len() + id_len;
        let id = &remaining[pos..end];
        out.push_str(&format!(
            "\x1b]8;;https://rustsec.org/advisories/{id}.html\x1b\\{id}\x1b]8;;\x1b\\"
        ));
        remaining = &remaining[end..];
    }
    out.push_str(remaining);
    out
}

fn license_warning_body(finding: &LicenseFinding) -> String {
    let scope = scope_label(finding.direct);
    if finding.detail.is_empty() {
        scope.to_string()
    } else {
        format!("{}; {}", finding.detail, scope)
    }
}

/// Render the default grouped text report.
pub fn render_text(report: &CheckReport, options: &RenderOptions) -> String {
    let use_color = options.use_color;
    let direct_names: BTreeSet<&str> = report.direct.iter().map(|row| row.name.as_str()).collect();
    let mut out = String::new();

    for line in context_lines(report, use_color) {
        let _ = writeln!(out, "{line}");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "Security ({})", report.security.len());
    if report.security.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for finding in &report.security {
            let label = paint(
                &format!("[{}]", finding.kind.label()),
                finding.kind.tone(),
                use_color,
            );
            let id = if finding.id.is_empty() {
                String::new()
            } else {
                format!(" {}", rustsec_advisory_link(&finding.id))
            };
            let body = security_warning_body(finding);
            let _ = writeln!(
                out,
                "  - {label}{id} {} {}: {body}",
                finding.package, finding.version
            );
            if !finding.direct {
                write_reverse_dependency_hint(&mut out, &finding.package);
            }
        }
    }

    let mut license_findings: Vec<&LicenseFinding> = report.license_findings.iter().collect();
    license_findings.sort_by(|left, right| {
        license_finding_priority(left.kind)
            .cmp(&license_finding_priority(right.kind))
            .then_with(|| left.package.cmp(&right.package))
            .then_with(|| left.version.cmp(&right.version))
            .then_with(|| left.kind.label().cmp(right.kind.label()))
    });

    let _ = writeln!(out);
    let _ = writeln!(out, "License findings ({})", license_findings.len());
    if license_findings.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for finding in license_findings {
            let label = paint(
                &format!("[{}]", finding.kind.label()),
                finding.kind.tone(),
                use_color,
            );
            let license = finding
                .license
                .as_ref()
                .map(|text| format!(" ({text})"))
                .unwrap_or_default();
            let body = license_warning_body(finding);
            if finding.detail.is_empty() {
                let _ = writeln!(
                    out,
                    "  - {label} {} {}{license}; {body}",
                    finding.package, finding.version
                );
            } else {
                let _ = writeln!(
                    out,
                    "  - {label} {} {}{license}: {body}",
                    finding.package, finding.version
                );
            }
            if !finding.direct {
                write_reverse_dependency_hint(&mut out, &finding.package);
            }
        }
    }

    let mut license_changes: Vec<&LicenseChange> = report.license_changes.iter().collect();
    license_changes.sort_by(|left, right| {
        license_change_priority(left.to_risk)
            .cmp(&license_change_priority(right.to_risk))
            .then_with(|| left.package.cmp(&right.package))
            .then_with(|| left.from_version.cmp(&right.from_version))
            .then_with(|| left.to_version.cmp(&right.to_version))
    });

    let _ = writeln!(out);
    let _ = writeln!(out, "License changes ({})", license_changes.len());
    if license_changes.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for change in license_changes {
            let label = paint(
                &format!("[{}]", change.to_risk.label()),
                change.tone(),
                use_color,
            );
            let _ = writeln!(
                out,
                "  - {label} {} {} -> {}: {}",
                change.package, change.from_version, change.to_version, change.detail
            );
            if !direct_names.contains(change.package.as_str()) {
                write_reverse_dependency_hint(&mut out, &change.package);
            }
        }
    }

    let direct_rows: Vec<&DependencyRow> = report
        .direct
        .iter()
        .filter(|row| !is_quiet_dependency_row(row))
        .collect();
    let _ = writeln!(out);
    let _ = writeln!(out, "Direct dependencies ({})", direct_rows.len());
    if direct_rows.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for row in direct_rows {
            render_text_row(&mut out, row, use_color, options.verbose);
        }
    }

    if report.include_transitive {
        let transitive_rows: Vec<&DependencyRow> = report
            .transitive
            .iter()
            .filter(|row| !is_quiet_dependency_row(row))
            .collect();
        let _ = writeln!(out);
        let _ = writeln!(out, "Transitive dependencies ({})", transitive_rows.len());
        if transitive_rows.is_empty() {
            let _ = writeln!(out, "  none");
        } else {
            for row in transitive_rows {
                render_text_row(&mut out, row, use_color, options.verbose);
                write_reverse_dependency_hint(&mut out, &row.name);
            }
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "Notices ({})", report.notices.len());
    if report.notices.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for notice in &report.notices {
            let label = paint(&format!("[{}]", notice.kind), notice.tone, use_color);
            let version = notice
                .version
                .as_ref()
                .map(|version| format!(" {version}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "  - {label} {}{version}: {}",
                notice.package, notice.detail
            );
            if !direct_names.contains(notice.package.as_str()) {
                write_reverse_dependency_hint(&mut out, &notice.package);
            }
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "Skipped / unavailable ({})", report.skipped.len());
    if report.skipped.is_empty() {
        let _ = writeln!(out, "  none");
    } else {
        for skipped in &report.skipped {
            let label = paint(&format!("[{}]", skipped.category), Tone::Gray, use_color);
            if skipped.package == "-" {
                let _ = writeln!(out, "  - {label} {}", skipped.detail);
                continue;
            }
            let version = skipped
                .version
                .as_ref()
                .map(|version| format!(" {version}"))
                .unwrap_or_default();
            let text = format!("{label} {}{version}: {}", skipped.package, skipped.detail);
            let _ = writeln!(out, "  - {text}");
        }
    }

    out
}

/// Under a transitive finding, suggest the command that reveals its reverse
/// dependency chain.
fn write_reverse_dependency_hint(out: &mut String, package: &str) {
    let _ = writeln!(
        out,
        "      Run `cargo tree --target all -i {package}` to find the reverse dependency chain."
    );
}

fn render_text_row(out: &mut String, row: &DependencyRow, use_color: bool, verbose: bool) {
    let version = version_with_requirement(&row.current.to_string(), row.requirement.as_deref());
    let status = paint(display_status_label(row), row.status_tone(), use_color);
    let _ = writeln!(out, "  - {} {version} [{status}]", row.name);
    let info = dependency_info(row, verbose);
    if !info.is_empty() {
        let _ = writeln!(out, "      {}", info.join("; "));
    }
}

/// Apply the shared compact report table style: only a header separator line,
/// no borders, single-space padding, and colors only when `use_color` is set.
pub(crate) fn style_table(table: &mut Table, use_color: bool) {
    table.load_style(TableStyle::new().header_separator(LineStyle::none().fill('─').junction('─')));
    table.set_content_arrangement(ContentArrangement::Disabled);
    if use_color {
        // `use_color` is only true when stdout is a terminal and `NO_COLOR`
        // is not set (or a test explicitly forces color). Tell crossterm to
        // honor that explicit decision even if the host environment has
        // `NO_COLOR` set for unrelated tools.
        crossterm::style::force_color_output(true);
        table.enforce_styling();
    } else {
        table.force_no_tty();
    }
    for column in table.column_iter_mut() {
        column.set_padding((1, 1));
    }
}

/// Build a table header cell, bold only when colors are enabled.
pub(crate) fn header_cell(text: &str, use_color: bool) -> Cell {
    let cell = Cell::new(text);
    if use_color {
        cell.add_attribute(Attribute::Bold)
    } else {
        cell
    }
}

pub(crate) fn styled_cell(text: impl Into<String>, tone: Tone, use_color: bool) -> Cell {
    let cell = Cell::new(text.into());
    if !use_color {
        return cell;
    }
    match tone {
        Tone::RedBold => cell.fg(Color::Red).add_attribute(Attribute::Bold),
        Tone::Red => cell.fg(Color::Red),
        Tone::Yellow => cell.fg(Color::Yellow),
        Tone::Cyan => cell.fg(Color::Cyan),
        Tone::Green => cell.fg(Color::Green),
        Tone::Gray => cell.fg(Color::DarkGrey),
        Tone::Plain => cell,
    }
}

/// Sort category for table rows and warnings within a row.
///
/// The declaration order is the display priority: variants earlier in the enum
/// appear first in the rendered table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TableCategory {
    Vulnerability,
    Unsound,
    Yanked,
    RestrictedLicense,
    Unmaintained,
    LicenseIssue,
    BreakingUpdate,
    RequirementUpdate,
    CompatibleUpdate,
    Stale,
    UpToDate,
    Msrv,
    Notice,
    Skipped,
    Other,
}

fn security_category(kind: SecurityKind) -> TableCategory {
    match kind {
        SecurityKind::Vulnerability => TableCategory::Vulnerability,
        SecurityKind::Unsound => TableCategory::Unsound,
        SecurityKind::Yanked => TableCategory::Yanked,
        SecurityKind::Unmaintained => TableCategory::Unmaintained,
        SecurityKind::Notice => TableCategory::Notice,
    }
}

fn license_finding_category(kind: LicenseFindingKind) -> TableCategory {
    match kind {
        LicenseFindingKind::Restricted => TableCategory::RestrictedLicense,
        LicenseFindingKind::WeakCopyleft
        | LicenseFindingKind::Missing
        | LicenseFindingKind::Unrecognized
        | LicenseFindingKind::LicenseFile => TableCategory::LicenseIssue,
    }
}

fn license_risk_category(risk: LicenseRisk) -> TableCategory {
    match risk {
        LicenseRisk::Restricted => TableCategory::RestrictedLicense,
        LicenseRisk::WeakCopyleft | LicenseRisk::Invalid | LicenseRisk::Missing => {
            TableCategory::LicenseIssue
        }
        LicenseRisk::Allowed => TableCategory::Other,
    }
}

fn dependency_category(row: &DependencyRow) -> TableCategory {
    if row.current_yanked {
        return TableCategory::Yanked;
    }
    match row.status {
        UpdateStatus::BreakingUpdate => TableCategory::BreakingUpdate,
        UpdateStatus::RequirementUpdate => TableCategory::RequirementUpdate,
        UpdateStatus::CompatibleUpdate => TableCategory::CompatibleUpdate,
        UpdateStatus::UpToDate if row.current_stale || row.latest_stale => TableCategory::Stale,
        UpdateStatus::UpToDate => TableCategory::UpToDate,
    }
}

fn notice_category(kind: &str) -> TableCategory {
    if kind == "MSRV" {
        TableCategory::Msrv
    } else {
        TableCategory::Notice
    }
}

struct TableWarning {
    text: String,
    category: TableCategory,
}

struct TableRow {
    crate_name: String,
    version: String,
    warnings: Vec<TableWarning>,
    tone: Tone,
}

impl TableRow {
    fn new(crate_name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            crate_name: crate_name.into(),
            version: version.into(),
            warnings: Vec::new(),
            tone: Tone::Plain,
        }
    }

    fn add_warning(&mut self, warning: String, tone: Tone, category: TableCategory) {
        self.warnings.push(TableWarning {
            text: warning,
            category,
        });
        if tone_severity(tone) > tone_severity(self.tone) {
            self.tone = tone;
        }
    }

    fn category(&self) -> TableCategory {
        self.warnings
            .iter()
            .map(|warning| warning.category)
            .min()
            .unwrap_or(TableCategory::Other)
    }

    fn warning_text(&self) -> String {
        let mut warnings: Vec<&TableWarning> = self.warnings.iter().collect();
        warnings.sort_by_key(|warning| warning.category);
        warnings
            .into_iter()
            .map(|warning| warning.text.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn tone_severity(tone: Tone) -> u8 {
    match tone {
        Tone::Plain => 0,
        Tone::Gray => 1,
        Tone::Green => 2,
        Tone::Cyan => 3,
        Tone::Yellow => 4,
        Tone::Red => 5,
        Tone::RedBold => 6,
    }
}

fn add_table_warning(
    rows: &mut Vec<TableRow>,
    crate_name: &str,
    version: &str,
    warning: String,
    tone: Tone,
    category: TableCategory,
) {
    if let Some(row) = rows
        .iter_mut()
        .find(|row| row.crate_name == crate_name && row.version == version)
    {
        row.add_warning(warning, tone, category);
        return;
    }
    let mut row = TableRow::new(crate_name, version);
    row.add_warning(warning, tone, category);
    rows.push(row);
}

fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    match (semver::Version::parse(left), semver::Version::parse(right)) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        _ => left.cmp(right),
    }
}

fn compare_table_rows(left: &TableRow, right: &TableRow) -> std::cmp::Ordering {
    left.category()
        .cmp(&right.category())
        .then_with(|| {
            left.crate_name
                .to_ascii_lowercase()
                .cmp(&right.crate_name.to_ascii_lowercase())
        })
        .then_with(|| compare_versions(&left.version, &right.version))
        .then_with(|| left.crate_name.cmp(&right.crate_name))
        .then_with(|| left.version.cmp(&right.version))
}

/// Render the compact `comfy-table` report.
pub fn render_table(report: &CheckReport, options: &RenderOptions) -> String {
    let use_color = options.use_color;
    let mut rows: Vec<TableRow> = Vec::new();
    let version_requirements: Vec<(String, String, String)> = report
        .direct
        .iter()
        .filter_map(|row| {
            row.requirement.as_ref().map(|requirement| {
                (
                    row.name.clone(),
                    row.current.to_string(),
                    requirement.clone(),
                )
            })
        })
        .collect();

    for finding in &report.security {
        let body = security_warning_body(finding);
        let warning = if finding.id.is_empty() {
            format!("[{}] {body}", finding.kind.label())
        } else {
            format!("[{}] {}: {body}", finding.kind.label(), finding.id)
        };
        add_table_warning(
            &mut rows,
            &finding.package,
            &finding.version.to_string(),
            warning,
            finding.kind.tone(),
            security_category(finding.kind),
        );
    }

    for finding in &report.license_findings {
        let body = license_warning_body(finding);
        let warning = match (finding.license.as_deref(), finding.detail.is_empty()) {
            (Some(license), true) => format!("[{}] {license}; {body}", finding.kind.label()),
            (Some(license), false) => format!("[{}] {license}: {body}", finding.kind.label()),
            (None, _) => format!("[{}] {body}", finding.kind.label()),
        };
        add_table_warning(
            &mut rows,
            &finding.package,
            &finding.version.to_string(),
            warning,
            finding.kind.tone(),
            license_finding_category(finding.kind),
        );
    }

    for change in &report.license_changes {
        let warning = format!(
            "[{}] license change to {}: {}",
            change.to_risk.label(),
            change.to_version,
            change.detail
        );
        add_table_warning(
            &mut rows,
            &change.package,
            &change.from_version.to_string(),
            warning,
            change.tone(),
            license_risk_category(change.to_risk),
        );
    }

    for row in report.direct.iter().chain(report.transitive.iter()) {
        let version = row.current.to_string();
        if is_quiet_dependency_row(row) {
            continue;
        }
        let category = dependency_category(row);
        add_table_warning(
            &mut rows,
            &row.name,
            &version,
            display_status_label(row).to_string(),
            row.status_tone(),
            category,
        );

        let info = dependency_info(row, options.verbose);
        let info_tone = if row.current_stale
            || row.latest_stale
            || row
                .notes
                .iter()
                .any(|note| note.starts_with("breaking update available"))
        {
            Tone::Yellow
        } else {
            Tone::Plain
        };
        if !info.is_empty() {
            add_table_warning(
                &mut rows,
                &row.name,
                &version,
                info.join("; "),
                info_tone,
                category,
            );
        }
    }

    for notice in &report.notices {
        let warning = format!("[{}] {}", notice.kind, notice.detail);
        let category = notice_category(&notice.kind);
        if let Some(row) = rows.iter_mut().find(|row| {
            row.crate_name == notice.package
                && notice
                    .version
                    .as_ref()
                    .is_some_and(|version| row.version == version.to_string())
        }) {
            row.add_warning(warning, notice.tone, category);
        } else if let Some(row) = rows.iter_mut().find(|row| row.crate_name == notice.package) {
            row.add_warning(warning, notice.tone, category);
        } else {
            let version = notice
                .version
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_else(|| "-".to_string());
            add_table_warning(
                &mut rows,
                &notice.package,
                &version,
                warning,
                notice.tone,
                category,
            );
        }
    }

    for skipped in &report.skipped {
        let warning = format!("[{}] {}", skipped.category, skipped.detail);
        let version = skipped
            .version
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "-".to_string());
        add_table_warning(
            &mut rows,
            &skipped.package,
            &version,
            warning,
            Tone::Gray,
            TableCategory::Skipped,
        );
    }

    rows.sort_by(compare_table_rows);

    let mut out = String::new();
    for line in context_lines(report, use_color) {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);

    let mut table = Table::new();
    style_table(&mut table, use_color);
    table.set_header(vec![
        header_cell("Crate", use_color),
        header_cell("Version", use_color),
        header_cell("Warning", use_color),
    ]);

    if rows.is_empty() {
        table.add_row(vec![
            Cell::new("-"),
            Cell::new("-"),
            styled_cell("OK: no findings", Tone::Green, use_color),
        ]);
    } else {
        for row in rows {
            let warning = row.warning_text();
            let version = table_version_label(&row.crate_name, &row.version, &version_requirements);
            table.add_row(vec![
                Cell::new(row.crate_name),
                Cell::new(version),
                styled_cell(warning, row.tone, use_color),
            ]);
        }
    }

    let table_text = table.to_string();
    let table_text = if use_color {
        hyperlink_rustsec_ids(&table_text)
    } else {
        table_text
    };
    let _ = writeln!(out, "{table_text}");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use semver::Version;

    use crate::check::model::{
        AdvisoryDbStatus, DependencyRow, LicenseChange, LicenseFinding, LicenseFindingKind,
        LicenseRisk, Notice, SecurityFinding, SecurityKind, SkippedItem, UpdateStatus,
    };

    fn sample_report() -> CheckReport {
        CheckReport {
            manifest_path: PathBuf::from("/tmp/demo/Cargo.toml"),
            include_transitive: false,
            offline: true,
            cache_snapshot_age_secs: None,
            cache_max_age_days: 7,
            stale_days: 365,
            project_msrv: Some(Version::new(1, 75, 0)),
            advisory_db: AdvisoryDbStatus::Loaded {
                path: PathBuf::from("/tmp/cache/advisory-db"),
                refreshed: false,
                warning: None,
            },
            security: vec![
                SecurityFinding {
                    kind: SecurityKind::Vulnerability,
                    id: "RUSTSEC-2024-0001".to_string(),
                    package: "demo".to_string(),
                    version: Version::new(1, 0, 0),
                    title: "Demo vulnerability".to_string(),
                    patched: vec![">= 1.2.0".to_string()],
                    direct: true,
                },
                SecurityFinding {
                    kind: SecurityKind::Yanked,
                    id: String::new(),
                    package: "old".to_string(),
                    version: Version::new(0, 1, 0),
                    title: "select a non-yanked version".to_string(),
                    patched: Vec::new(),
                    direct: false,
                },
            ],
            license_findings: vec![LicenseFinding {
                kind: LicenseFindingKind::Restricted,
                package: "gpl-crate".to_string(),
                version: Version::new(1, 0, 0),
                license: Some("GPL-3.0".to_string()),
                detail: String::new(),
                direct: false,
            }],
            license_changes: vec![LicenseChange {
                package: "demo".to_string(),
                from_version: Version::new(1, 0, 0),
                from_license: Some("MIT".to_string()),
                to_version: Version::new(2, 0, 0),
                to_license: Some("GPL-3.0".to_string()),
                to_risk: LicenseRisk::Restricted,
                detail: "MIT -> GPL-3.0".to_string(),
            }],
            direct: vec![DependencyRow {
                name: "demo".to_string(),
                current: Version::new(1, 0, 0),
                requirement: Some("^1.0".to_string()),
                members: vec!["app".to_string()],
                status: UpdateStatus::CompatibleUpdate,
                latest_compatible: Some(Version::new(1, 2, 0)),
                latest_overall: Some(Version::new(2, 0, 0)),
                current_age_days: Some(400),
                latest_compatible_age_days: Some(30),
                latest_age_days: Some(10),
                current_stale: true,
                latest_stale: false,
                current_yanked: false,
                prerelease_only: None,
                msrv_issues: Vec::new(),
                notes: vec![
                    "breaking update available: 2.0.0".to_string(),
                    "locked version is 400 days old (stale > 365 days)".to_string(),
                ],
            }],
            transitive: Vec::new(),
            notices: vec![Notice {
                kind: "MSRV".to_string(),
                package: "demo".to_string(),
                version: Some(Version::new(1, 2, 0)),
                detail: "1.90.0 > 1.75.0".to_string(),
                tone: Tone::Yellow,
            }],
            skipped: vec![SkippedItem {
                category: "METADATA".to_string(),
                package: "missing".to_string(),
                version: Some(Version::new(1, 0, 0)),
                detail: "not cached (offline)".to_string(),
            }],
            packages_checked: 4,
            cache_dir: PathBuf::from("/tmp/cache"),
        }
    }

    fn strip_ansi(text: &str) -> String {
        let mut result = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        for next in chars.by_ref() {
                            if next == 'm' {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        while let Some(next) = chars.next() {
                            if next == '\x07' {
                                break;
                            }
                            if next == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                result.push(ch);
            }
        }
        result
    }

    #[test]
    fn color_decision_respects_tty_and_no_color() {
        assert!(should_use_color(true, false));
        assert!(!should_use_color(true, true));
        assert!(!should_use_color(false, false));
        assert!(!should_use_color(false, true));
    }

    #[test]
    fn text_report_preserves_labels_without_color() {
        let report = sample_report();
        let text = render_text(
            &report,
            &RenderOptions {
                table: false,
                use_color: false,
                verbose: false,
            },
        );
        assert!(!text.contains('\x1b'));
        assert!(text.contains("Security (2)"));
        assert!(text.contains("[VULNERABILITY] [RUSTSEC-2024-0001](https://rustsec.org/advisories/RUSTSEC-2024-0001.html) demo 1.0.0"));
        assert!(text.contains("[YANKED] old 0.1.0"));
        assert!(text.contains("[RESTRICTED] gpl-crate 1.0.0 (GPL-3.0); transitive"));
        assert!(!text.contains("strong copyleft"));
        assert!(text.contains("License changes (1)"));
        assert!(text.contains("[RESTRICTED] demo 1.0.0 -> 2.0.0: MIT -> GPL-3.0"));
        assert!(!text.contains("license changed from"));
        assert!(text.contains("demo 1.0.0/^1.0 [COMPATIBLE UPDATE]"));
        assert!(
            text.contains("locked(400 days), compatible: 1.2.0(30 days); overall: 2.0.0(10 days)")
        );
        assert!(!text.contains("age: locked"));
        assert!(!text.contains("requirement:"));
        assert!(text.contains("[MSRV] demo 1.2.0: 1.90.0 > 1.75.0"));
        assert!(text.contains("[METADATA] missing 1.0.0"));
        assert!(text.contains("no files modified"));
    }

    #[test]
    fn text_report_hints_reverse_dependency_chain_for_transitive_findings() {
        let report = sample_report();
        let options = |table| RenderOptions {
            table,
            use_color: false,
            verbose: false,
        };
        let text = render_text(&report, &options(false));
        let table = render_table(&report, &options(true));

        assert!(text.contains(
            "  - [YANKED] old 0.1.0: select a non-yanked version [transitive]\n      Run `cargo tree --target all -i old` to find the reverse dependency chain.\n"
        ));
        assert!(text.contains(
            "  - [RESTRICTED] gpl-crate 1.0.0 (GPL-3.0); transitive\n      Run `cargo tree --target all -i gpl-crate` to find the reverse dependency chain.\n"
        ));
        assert_eq!(text.matches("cargo tree").count(), 2);
        assert!(!text.contains("-i demo"));
        assert!(!text.contains("-i <crate>"));
        assert!(!text.contains("transitive findings ("));
        assert!(!table.contains("cargo tree"));
    }

    #[test]
    fn text_report_hints_reverse_dependency_chain_for_transitive_license_change_and_notice() {
        let mut report = sample_report();
        report.security.clear();
        report.license_findings.clear();
        report.license_changes = vec![LicenseChange {
            package: "gpl-crate".to_string(),
            from_version: Version::new(1, 0, 0),
            from_license: Some("MIT".to_string()),
            to_version: Version::new(2, 0, 0),
            to_license: Some("GPL-3.0".to_string()),
            to_risk: LicenseRisk::Restricted,
            detail: "MIT -> GPL-3.0".to_string(),
        }];
        report.notices = vec![Notice {
            kind: "MSRV".to_string(),
            package: "old".to_string(),
            version: Some(Version::new(1, 0, 0)),
            detail: "1.90.0 > 1.75.0".to_string(),
            tone: Tone::Yellow,
        }];

        let options = |table| RenderOptions {
            table,
            use_color: false,
            verbose: false,
        };
        let text = render_text(&report, &options(false));
        assert!(text.contains(
            "  - [RESTRICTED] gpl-crate 1.0.0 -> 2.0.0: MIT -> GPL-3.0\n      Run `cargo tree --target all -i gpl-crate` to find the reverse dependency chain.\n"
        ));
        assert!(text.contains(
            "  - [MSRV] old 1.0.0: 1.90.0 > 1.75.0\n      Run `cargo tree --target all -i old` to find the reverse dependency chain.\n"
        ));
        assert_eq!(text.matches("cargo tree").count(), 2);
        assert!(!text.contains("-i demo"));
        assert!(!text.contains("transitive findings ("));
        let table = render_table(&report, &options(true));
        assert!(!table.contains("cargo tree"));
    }

    #[test]
    fn text_report_omits_reverse_dependency_hint_without_transitive_findings() {
        let mut report = sample_report();
        report.security.retain(|finding| finding.direct);
        report.license_findings.retain(|finding| finding.direct);
        report.transitive.clear();

        let text = render_text(
            &report,
            &RenderOptions {
                table: false,
                use_color: false,
                verbose: false,
            },
        );
        assert!(!text.contains("cargo tree"));
    }

    #[test]
    fn text_report_hints_reverse_dependency_chain_for_transitive_update_rows() {
        let mut report = sample_report();
        report.security.clear();
        report.license_findings.clear();
        report.license_changes.clear();
        report.notices.clear();
        report.skipped.clear();
        report.include_transitive = true;
        let mut row = report.direct[0].clone();
        row.name = "transitive-update".to_string();
        row.requirement = None;
        row.members.clear();
        row.status = UpdateStatus::CompatibleUpdate;
        row.current_stale = false;
        row.latest_stale = false;
        row.notes.clear();
        report.transitive = vec![row];

        let text = render_text(
            &report,
            &RenderOptions {
                table: false,
                use_color: false,
                verbose: false,
            },
        );
        let row_pos = text
            .find("  - transitive-update 1.0.0 [COMPATIBLE UPDATE]\n")
            .expect("missing transitive update row");
        let hint_pos = text
            .find("      Run `cargo tree --target all -i transitive-update` to find the reverse dependency chain.\n")
            .expect("missing cargo tree hint");
        let notices_pos = text.find("Notices (0)").unwrap();
        assert!(row_pos < hint_pos && hint_pos < notices_pos);
        assert_eq!(text.matches("cargo tree").count(), 1);
        assert!(!text.contains("-i demo"));
    }

    #[test]
    fn unmaintained_warning_omits_redundant_title_in_both_formats() {
        let mut report = sample_report();
        report.security.push(SecurityFinding {
            kind: SecurityKind::Unmaintained,
            id: "RUSTSEC-2026-0192".to_string(),
            package: "ttf-parser".to_string(),
            version: Version::new(0, 5, 0),
            title: "`ttf-parser` is unmaintained".to_string(),
            patched: Vec::new(),
            direct: true,
        });
        let options = |table| RenderOptions {
            table,
            use_color: false,
            verbose: false,
        };
        let text = render_text(&report, &options(false));
        let table = render_table(&report, &options(true));

        let text_line = text
            .lines()
            .find(|line| line.contains("UNMAINTAINED"))
            .unwrap();
        let table_line = table
            .lines()
            .find(|line| line.contains("ttf-parser"))
            .unwrap();
        assert!(text_line.contains(
            "[UNMAINTAINED] [RUSTSEC-2026-0192](https://rustsec.org/advisories/RUSTSEC-2026-0192.html) ttf-parser 0.5.0: direct"
        ));
        assert!(table_line.contains("[UNMAINTAINED] RUSTSEC-2026-0192: direct"));
        for line in [text_line, table_line] {
            assert!(!line.contains("is unmaintained"));
            assert!(!line.contains("[direct]"));
        }
    }

    #[test]
    fn text_report_applies_color_rules() {
        let report = sample_report();
        let text = render_text(
            &report,
            &RenderOptions {
                table: false,
                use_color: true,
                verbose: false,
            },
        );
        assert!(text.contains("\x1b[1;31m[VULNERABILITY]\x1b[0m"));
        assert!(text.contains("\x1b[1;31m[YANKED]\x1b[0m"));
        assert!(text.contains("\x1b[1;31m[RESTRICTED]\x1b[0m"));
        assert!(text.contains("\x1b[36mCOMPATIBLE UPDATE\x1b[0m"));
        assert!(text.contains("\x1b[33m[MSRV]\x1b[0m"));
        assert!(text.contains("\x1b[90m[METADATA]\x1b[0m"));
    }

    #[test]
    fn table_has_only_a_header_separator_and_no_borders() {
        let report = sample_report();
        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        assert!(!table.contains('\x1b'));
        let lines: Vec<&str> = table.lines().collect();
        let separator_lines: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty()
                    && trimmed.chars().all(|ch| ch == '─' || ch == ' ')
                    && trimmed.contains('─')
            })
            .collect();
        // One border only, plus the horizontal age text is not all dashes.
        assert_eq!(separator_lines.len(), 1);
        for ch in [
            '│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼', '╞', '╪', '═', '+', '|',
        ] {
            assert!(
                !table.contains(ch),
                "table contains border character {ch:?}"
            );
        }
        assert!(table.contains("VULNERABILITY"));
        assert!(table.contains("COMPATIBLE UPDATE"));
        assert!(table.contains("METADATA"));
        assert!(!table.contains("Kind"));
        let header_index = lines
            .iter()
            .position(|line| {
                line.contains("Crate") && line.contains("Version") && line.contains("Warning")
            })
            .unwrap();
        let header = lines[header_index];
        for old_column in ["Kind", "Status", "Latest", "Age", "Details"] {
            assert!(
                !header.contains(old_column),
                "unexpected old column {old_column:?} in header {header:?}"
            );
        }
        let separator_index = lines
            .iter()
            .position(|line| separator_lines.contains(line))
            .unwrap();
        assert_eq!(separator_index, header_index + 1);
        // The header separator must be directly under the header.
        let content_rows = lines[separator_index + 1..]
            .iter()
            .filter(|line| !line.trim().is_empty())
            .count();
        assert_eq!(content_rows, 4);
        // All warnings for a crate/version are integrated into one row.
        let demo = lines
            .iter()
            .find(|line| line.trim_start().starts_with("demo "))
            .unwrap();
        for expected in [
            "[VULNERABILITY]",
            "[RESTRICTED] license change to 2.0.0: MIT -> GPL-3.0",
            "COMPATIBLE UPDATE",
            "locked(400 days), compatible: 1.2.0(30 days); overall: 2.0.0(10 days)",
            "[MSRV] 1.90.0 > 1.75.0",
        ] {
            assert!(
                demo.contains(expected),
                "demo row is missing {expected:?}: {demo}"
            );
        }
        assert!(demo.contains("1.0.0/^1.0"));
        assert!(!demo.contains("requirement:"));
        assert!(!demo.contains("notes:"));
        assert!(!demo.contains("(stale)"));

        let gpl = lines
            .iter()
            .find(|line| line.trim_start().starts_with("gpl-crate "))
            .unwrap();
        assert!(gpl.contains("[RESTRICTED] GPL-3.0; transitive"));
    }

    #[test]
    fn table_omits_clean_rows_and_simplifies_age_labels() {
        let mut report = sample_report();
        let template = report.direct[0].clone();
        report.security.clear();
        report.license_findings.clear();
        report.license_changes.clear();
        report.notices.clear();
        report.skipped.clear();

        let mut clean = template.clone();
        clean.name = "env_logger".to_string();
        clean.current = Version::new(0, 11, 13);
        clean.requirement = Some("0.11".to_string());
        clean.status = UpdateStatus::UpToDate;
        clean.latest_compatible = Some(Version::new(0, 11, 13));
        clean.latest_overall = Some(Version::new(0, 11, 13));
        clean.current_age_days = Some(16);
        clean.latest_age_days = Some(16);
        clean.current_stale = false;
        clean.latest_stale = false;
        clean.notes.clear();

        let mut stale = clean.clone();
        stale.name = "oldish".to_string();
        stale.current = Version::new(0, 25, 1);
        stale.requirement = Some("0.25".to_string());
        stale.latest_compatible = Some(Version::new(0, 25, 1));
        stale.latest_overall = Some(Version::new(0, 25, 1));
        stale.current_age_days = Some(755);
        stale.latest_age_days = Some(755);
        stale.current_stale = true;
        stale.latest_stale = true;
        stale.notes = vec![
            "locked version is 755 days old (stale > 365 days)".to_string(),
            "latest release is 755 days old (no new release for > 365 days)".to_string(),
        ];

        let mut fresh = clean.clone();
        fresh.name = "fresh".to_string();
        fresh.current = Version::new(3, 7, 0);
        fresh.latest_compatible = Some(Version::new(3, 7, 0));
        fresh.latest_overall = Some(Version::new(3, 7, 0));
        fresh.current_age_days = Some(70);
        fresh.latest_age_days = Some(70);

        let mut update = clean.clone();
        update.name = "update".to_string();
        update.current = Version::new(0, 37, 0);
        update.requirement = None;
        update.status = UpdateStatus::CompatibleUpdate;
        update.latest_compatible = Some(Version::new(0, 38, 1));
        update.latest_overall = Some(Version::new(0, 38, 1));
        update.current_age_days = Some(23);
        update.latest_age_days = Some(9);

        // Even extra notes/MSRV findings do not make a fresh locked==latest
        // dependency row appear in the table (other sections still report them).
        let mut fresh_with_note = fresh.clone();
        fresh_with_note.name = "fresh-note".to_string();
        fresh_with_note.notes = vec!["some note".to_string()];

        report.direct = vec![
            clean.clone(),
            stale.clone(),
            fresh.clone(),
            fresh_with_note,
            update.clone(),
        ];
        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        assert!(!table.contains("env_logger"));
        let stale_line = table
            .lines()
            .find(|line| line.trim_start().starts_with("oldish "))
            .unwrap();
        assert!(stale_line.contains("0.25.1/0.25"));
        assert!(stale_line.contains("STALE; latest: 755 days"));
        assert!(!stale_line.contains("requirement:"));
        assert!(!stale_line.contains("compatible:"));
        assert!(!stale_line.contains("overall:"));
        assert!(!stale_line.contains("locked"));
        assert!(!stale_line.contains("stale >"));
        assert!(!stale_line.contains("no new release"));

        assert!(!table.contains("fresh"));
        assert!(!table.contains("fresh-note"));

        // A quiet (fresh locked==latest) direct dependency that already has a
        // finding from another section keeps its declared requirement, since
        // it reflects the user's intent.
        let mut quiet_with_finding = clean.clone();
        quiet_with_finding.name = "quiet-finding".to_string();
        quiet_with_finding.requirement = Some("0.1".to_string());
        report.direct = vec![quiet_with_finding];
        report.license_findings = vec![LicenseFinding {
            kind: LicenseFindingKind::Restricted,
            package: "quiet-finding".to_string(),
            version: Version::new(0, 11, 13),
            license: Some("GPL-3.0".to_string()),
            detail: String::new(),
            direct: true,
        }];
        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        let finding_line = table
            .lines()
            .find(|line| line.trim_start().starts_with("quiet-finding "))
            .unwrap();
        assert!(finding_line.contains("0.11.13/0.1"));
        assert!(finding_line.contains("[RESTRICTED] GPL-3.0; direct"));
        assert!(!finding_line.contains("requirement:"));
        assert!(!finding_line.contains("UP TO DATE"));

        report.direct = vec![stale, update.clone()];
        report.license_findings.clear();
        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        let update_line = table
            .lines()
            .find(|line| line.trim_start().starts_with("update "))
            .unwrap();
        assert!(update_line.contains("COMPATIBLE UPDATE; locked(23 days); latest 0.38.1(9 days)"));

        // Fresh update targets are filtered while building rows; any update row
        // that reaches the renderer is shown in both formats.
        let mut fresh_update = update.clone();
        fresh_update.name = "fresh-release".to_string();
        fresh_update.current = Version::new(0, 5, 15);
        fresh_update.latest_compatible = Some(Version::new(0, 5, 19));
        fresh_update.latest_overall = Some(Version::new(0, 5, 19));
        fresh_update.current_age_days = Some(273);
        fresh_update.latest_age_days = Some(2);

        report.direct = vec![fresh_update];
        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        assert!(table.contains("fresh-release"));
        assert!(table.contains("latest 0.5.19(2 days)"));
    }

    #[test]
    fn table_colors_status_cells_and_can_be_stripped() {
        let report = sample_report();
        let colored = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: true,
                verbose: false,
            },
        );
        assert!(colored.contains("\x1b["));
        assert!(colored.contains(
            "\x1b]8;;https://rustsec.org/advisories/RUSTSEC-2024-0001.html\x1b\\RUSTSEC-2024-0001\x1b]8;;\x1b\\"
        ));
        let plain = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        assert!(!plain.contains('\x1b'));
        assert!(!plain.contains("rustsec.org"));
        assert_eq!(strip_ansi(&colored), plain);
    }

    #[test]
    fn rustsec_advisory_ids_render_as_links() {
        assert_eq!(
            rustsec_advisory_link("RUSTSEC-2026-0192"),
            "[RUSTSEC-2026-0192](https://rustsec.org/advisories/RUSTSEC-2026-0192.html)"
        );
        assert_eq!(rustsec_advisory_link("CVE-2024-0001"), "CVE-2024-0001");
        assert_eq!(
            hyperlink_rustsec_ids("[VULNERABILITY] RUSTSEC-2026-0192: demo"),
            "[VULNERABILITY] \x1b]8;;https://rustsec.org/advisories/RUSTSEC-2026-0192.html\x1b\\RUSTSEC-2026-0192\x1b]8;;\x1b\\: demo"
        );
        assert_eq!(hyperlink_rustsec_ids("plain text"), "plain text");
    }

    #[test]
    fn text_and_table_report_the_same_dependency_findings() {
        let mut report = sample_report();
        report.security.clear();
        report.license_findings.clear();
        report.license_changes.clear();
        report.notices.clear();
        report.skipped.clear();
        report.transitive.clear();

        let template = report.direct[0].clone();
        let mut clean = template.clone();
        clean.name = "env_logger".to_string();
        clean.current = Version::new(0, 11, 13);
        clean.requirement = Some("0.11".to_string());
        clean.status = UpdateStatus::UpToDate;
        clean.latest_compatible = Some(Version::new(0, 11, 13));
        clean.latest_overall = Some(Version::new(0, 11, 13));
        clean.current_age_days = Some(16);
        clean.latest_age_days = Some(16);
        clean.current_stale = false;
        clean.latest_stale = false;
        clean.notes.clear();

        let mut stale = clean.clone();
        stale.name = "oldish".to_string();
        stale.current = Version::new(0, 25, 1);
        stale.requirement = Some("0.25".to_string());
        stale.latest_compatible = Some(Version::new(0, 25, 1));
        stale.latest_overall = Some(Version::new(0, 25, 1));
        stale.current_age_days = Some(1900);
        stale.latest_age_days = Some(1900);
        stale.current_stale = true;
        stale.latest_stale = true;

        let mut prerelease_only = template.clone();
        prerelease_only.name = "pre-only".to_string();
        prerelease_only.requirement = Some("0.5".to_string());
        prerelease_only.current = Version::new(0, 5, 15);
        prerelease_only.status = UpdateStatus::UpToDate;
        prerelease_only.latest_compatible = Some(Version::new(0, 5, 15));
        prerelease_only.latest_overall = Some(Version::new(0, 5, 16));
        prerelease_only.prerelease_only = Some(Version::new(0, 5, 16));
        prerelease_only.current_age_days = Some(273);
        prerelease_only.latest_age_days = Some(2);
        prerelease_only.current_stale = false;
        prerelease_only.latest_stale = false;
        prerelease_only.notes.clear();

        let mut update = template.clone();
        update.name = "update".to_string();
        update.current = Version::new(0, 3, 0);
        update.requirement = Some("0.3".to_string());
        update.status = UpdateStatus::CompatibleUpdate;
        update.latest_compatible = Some(Version::new(0, 4, 0));
        update.latest_overall = Some(Version::new(0, 4, 0));
        update.current_age_days = Some(20);
        update.latest_age_days = Some(4);
        update.current_stale = false;
        update.latest_stale = false;
        update.notes.clear();

        report.direct = vec![clean, stale, prerelease_only, update];

        let options = |table| RenderOptions {
            table,
            use_color: false,
            verbose: false,
        };
        let text = render(&report, &options(false));
        let table = render(&report, &options(true));

        for rendered in [&text, &table] {
            assert!(!rendered.contains("env_logger"));
            assert!(!rendered.contains("pre-only"));
            assert!(rendered.contains("oldish"));
            assert!(rendered.contains("0.25.1/0.25"));
            assert!(rendered.contains("STALE"));
            assert!(rendered.contains("latest: 1900 days"));
            assert!(rendered.contains("update"));
            assert!(rendered.contains("0.3.0/0.3"));
            assert!(rendered.contains("COMPATIBLE UPDATE"));
            assert!(rendered.contains("locked(20 days); latest 0.4.0(4 days)"));
        }
        assert!(text.contains("Direct dependencies (2)"));
        let text_items = text
            .lines()
            .filter(|line| line.trim_start().starts_with("- "))
            .count();
        let table_rows = table
            .lines()
            .skip_while(|line| !line.contains("Warning"))
            .skip(2)
            .filter(|line| !line.trim().is_empty())
            .count();
        assert_eq!(text_items, 2);
        assert_eq!(table_rows, 2);
    }

    #[test]
    fn table_version_column_includes_requirement_and_verbose_members() {
        let report = sample_report();
        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: true,
            },
        );
        assert!(table.contains("1.0.0/^1.0"));
        assert!(!table.contains("requirement:"));
        assert!(table.contains("members: app"));

        // Exact requirements (with or without `=`) render only the version.
        for requirement in ["1.0.0", "=1.0.0"] {
            let mut report = sample_report();
            report.direct[0].requirement = Some(requirement.to_string());
            let table = render_table(
                &report,
                &RenderOptions {
                    table: true,
                    use_color: false,
                    verbose: false,
                },
            );
            let demo_line = table
                .lines()
                .find(|line| line.trim_start().starts_with("demo "))
                .unwrap();
            assert!(demo_line.contains(" 1.0.0 "));
            assert!(!demo_line.contains("1.0.0/"));
        }
    }

    #[test]
    fn table_sorts_rows_and_warnings_by_category() {
        let mut report = sample_report();
        let template = report.direct[0].clone();
        report.security.clear();
        report.license_findings.clear();
        report.license_changes.clear();
        report.direct.clear();
        report.transitive.clear();
        report.notices.clear();
        report.skipped.clear();

        let dependency = |name: &str, status: UpdateStatus| {
            let mut row = template.clone();
            row.name = name.to_string();
            row.requirement = Some("^1.0".to_string());
            row.status = status;
            row.current_stale = false;
            row.latest_stale = false;
            row.current_yanked = false;
            row.notes.clear();
            row.latest_compatible = Some(Version::new(1, 2, 0));
            row.latest_overall = Some(match status {
                UpdateStatus::BreakingUpdate => Version::new(2, 0, 0),
                UpdateStatus::UpToDate => Version::new(1, 0, 0),
                _ => Version::new(1, 2, 0),
            });
            if status == UpdateStatus::UpToDate {
                row.current_stale = true;
                row.latest_stale = true;
                row.current_age_days = Some(400);
                row.latest_age_days = Some(400);
            }
            row
        };

        report.security = vec![
            SecurityFinding {
                kind: SecurityKind::Vulnerability,
                id: "RUSTSEC-2026-0001".to_string(),
                package: "z-vuln".to_string(),
                version: Version::new(1, 0, 0),
                title: "Vulnerable".to_string(),
                patched: Vec::new(),
                direct: true,
            },
            SecurityFinding {
                kind: SecurityKind::Unmaintained,
                id: "RUSTSEC-2026-0002".to_string(),
                package: "unmaintained-crate".to_string(),
                version: Version::new(1, 0, 0),
                title: "Unmaintained".to_string(),
                patched: Vec::new(),
                direct: true,
            },
        ];
        report.license_findings = vec![
            LicenseFinding {
                kind: LicenseFindingKind::Restricted,
                package: "restricted-crate".to_string(),
                version: Version::new(1, 0, 0),
                license: Some("GPL-3.0".to_string()),
                detail: String::new(),
                direct: true,
            },
            LicenseFinding {
                kind: LicenseFindingKind::WeakCopyleft,
                package: "weak-crate".to_string(),
                version: Version::new(1, 0, 0),
                license: Some("MPL-2.0".to_string()),
                detail: String::new(),
                direct: true,
            },
        ];
        report.license_changes = vec![LicenseChange {
            package: "z-vuln".to_string(),
            from_version: Version::new(1, 0, 0),
            from_license: Some("MIT".to_string()),
            to_version: Version::new(2, 0, 0),
            to_license: Some("GPL-3.0".to_string()),
            to_risk: LicenseRisk::Restricted,
            detail: "MIT -> GPL-3.0".to_string(),
        }];
        let mut z_vuln = dependency("z-vuln", UpdateStatus::BreakingUpdate);
        z_vuln.requirement = Some("=1.0.0".to_string());
        report.direct = vec![
            z_vuln,
            dependency("stale-crate", UpdateStatus::UpToDate),
            dependency("compat-crate", UpdateStatus::CompatibleUpdate),
            dependency("a-compat", UpdateStatus::CompatibleUpdate),
            dependency("req-crate", UpdateStatus::RequirementUpdate),
            dependency("break-crate", UpdateStatus::BreakingUpdate),
        ];
        report.notices = vec![Notice {
            kind: "MSRV".to_string(),
            package: "msrv-crate".to_string(),
            version: Some(Version::new(1, 0, 0)),
            detail: "1.90.0 > 1.75.0".to_string(),
            tone: Tone::Yellow,
        }];
        report.skipped = vec![SkippedItem {
            category: "METADATA".to_string(),
            package: "missing".to_string(),
            version: Some(Version::new(1, 0, 0)),
            detail: "not cached (offline)".to_string(),
        }];

        let table = render_table(
            &report,
            &RenderOptions {
                table: true,
                use_color: false,
                verbose: false,
            },
        );
        let lines: Vec<&str> = table.lines().collect();
        let separator_index = lines
            .iter()
            .position(|line| line.trim_start().starts_with('─'))
            .unwrap();
        let crates: Vec<&str> = lines[separator_index + 1..]
            .iter()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.split_whitespace().next().unwrap())
            .collect();
        assert_eq!(
            crates,
            vec![
                "z-vuln",
                "restricted-crate",
                "unmaintained-crate",
                "weak-crate",
                "break-crate",
                "req-crate",
                "a-compat",
                "compat-crate",
                "stale-crate",
                "msrv-crate",
                "missing",
            ]
        );

        let z_vuln_line = lines
            .iter()
            .find(|line| line.trim_start().starts_with("z-vuln "))
            .unwrap();
        let vuln_pos = z_vuln_line.find("[VULNERABILITY]").unwrap();
        let restricted_pos = z_vuln_line.find("[RESTRICTED]").unwrap();
        let update_pos = z_vuln_line.find("BREAKING UPDATE").unwrap();
        let info_pos = z_vuln_line.find("locked(400 days)").unwrap();
        assert!(vuln_pos < restricted_pos);
        assert!(restricted_pos < update_pos);
        assert!(update_pos < info_pos);
    }

    #[test]
    fn text_license_sections_sort_by_risk_then_crate() {
        let mut report = sample_report();
        let finding = |kind: LicenseFindingKind, package: &str| LicenseFinding {
            kind,
            package: package.to_string(),
            version: Version::new(1, 0, 0),
            license: Some("MIT".to_string()),
            detail: String::new(),
            direct: true,
        };
        report.license_findings = vec![
            finding(LicenseFindingKind::LicenseFile, "b-license-file"),
            finding(LicenseFindingKind::WeakCopyleft, "a-weak"),
            finding(LicenseFindingKind::Restricted, "z-restricted"),
            finding(LicenseFindingKind::Unrecognized, "u-unrecognized"),
            finding(LicenseFindingKind::Missing, "m-missing"),
            finding(LicenseFindingKind::Restricted, "a-restricted"),
        ];
        let change = |risk: LicenseRisk, package: &str| LicenseChange {
            package: package.to_string(),
            from_version: Version::new(1, 0, 0),
            from_license: Some("MIT".to_string()),
            to_version: Version::new(2, 0, 0),
            to_license: Some("GPL-3.0".to_string()),
            to_risk: risk,
            detail: "MIT -> GPL-3.0".to_string(),
        };
        report.license_changes = vec![
            change(LicenseRisk::Allowed, "a-allowed"),
            change(LicenseRisk::Invalid, "a-invalid"),
            change(LicenseRisk::Restricted, "z-restricted"),
            change(LicenseRisk::WeakCopyleft, "a-weak"),
            change(LicenseRisk::Missing, "m-missing"),
            change(LicenseRisk::Restricted, "b-restricted"),
        ];

        let text = render_text(
            &report,
            &RenderOptions {
                table: false,
                use_color: false,
                verbose: false,
            },
        );

        fn section<'a>(text: &'a str, header: &str) -> Vec<&'a str> {
            let lines: Vec<&'a str> = text.lines().collect();
            let start = lines
                .iter()
                .position(|line| line.starts_with(header))
                .unwrap()
                + 1;
            lines[start..]
                .iter()
                .take_while(|line| !line.trim().is_empty())
                .copied()
                .collect()
        }

        fn assert_order(lines: &[&str], expected: &[&str]) {
            let joined = lines.join("\n");
            let mut cursor = 0;
            for name in expected {
                let position = joined[cursor..]
                    .find(name)
                    .unwrap_or_else(|| panic!("{name:?} missing or out of order in:\n{joined}"));
                cursor += position + name.len();
            }
        }

        let findings = section(&text, "License findings");
        assert_order(
            &findings,
            &[
                "a-restricted",
                "z-restricted",
                "a-weak",
                "m-missing",
                "u-unrecognized",
                "b-license-file",
            ],
        );

        let changes = section(&text, "License changes");
        assert_order(
            &changes,
            &[
                "b-restricted",
                "z-restricted",
                "a-weak",
                "m-missing",
                "a-invalid",
                "a-allowed",
            ],
        );
    }
}
