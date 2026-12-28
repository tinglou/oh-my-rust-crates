//! `cargo-undep` finds and removes unused `[workspace.dependencies]`.
//!
//! The tool scans every workspace member for dependency inheritance
//! (`workspace = true`) in normal, development, build, and target-specific
//! dependency tables. With no command it reports both unused workspace
//! dependencies and dependencies that can be hoisted. The `clean` command
//! removes unused entries; the `hoist` command moves compatible member
//! dependency sources into `[workspace.dependencies]`; the `sort` command
//! merges duplicate workspace dependencies and groups dependency tables by path
//! and crate category. The read-only `check` command reports available
//! updates, staleness, MSRV issues, RUSTSEC advisories, and license policy
//! findings for the workspace.

mod check;
mod cleaner;
mod cli;
mod git;
mod hoist;
mod manifest;
mod sort;
mod text;
mod workspace;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use comfy_table::{Cell, ContentArrangement, Table};

use check::model::{DependencyRow, SecurityKind, Tone, UpdateStatus};
use check::report::{
    color_enabled, dependency_info, display_status_label, header_cell, hyperlink_rustsec_ids,
    is_quiet_dependency_row, rustsec_advisory_link, security_warning_body, styled_cell,
    table_version_label, version_with_requirement,
};
use cli::{Args, Mode};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args = Args::parse()?;

    let current_dir = std::env::current_dir()
        .map_err(|error| format!("failed to get current directory: {error}"))?;
    let start = match &args.manifest_path {
        Some(path) => path.clone(),
        None => current_dir.clone(),
    };

    let manifest_path = workspace::find_workspace_manifest(&start)?;
    let workspace = match args.mode {
        // `sort` merges duplicate workspace dependencies, so it must tolerate a
        // manifest that the strict loader would reject.
        Some(Mode::Sort(_)) => workspace::Workspace::load_for_sort(&manifest_path)?,
        _ => workspace::Workspace::load(&manifest_path)?,
    };

    let verbose = args.verbose;
    match args.mode {
        None => report_all(&workspace, verbose, args.table),
        Some(Mode::Clean(change)) => run_clean(
            &workspace,
            change.fix,
            change.build,
            change.allow_dirty,
            &manifest_path,
        ),
        Some(Mode::Hoist(change)) => {
            let scope = hoist_scope(&workspace, &current_dir);
            run_hoist(
                &workspace,
                change.fix,
                change.build,
                change.allow_dirty,
                &manifest_path,
                scope,
                verbose,
            )
        }
        Some(Mode::Sort(change)) => run_sort(
            &workspace,
            change.fix,
            change.build,
            change.allow_dirty,
            &manifest_path,
        ),
        Some(Mode::Check(check_args)) => run_check(&workspace, check_args, verbose, args.table),
    }
}

/// Run the read-only `check` command.
///
/// Advisory findings, outdated dependencies, license issues, and unavailable
/// data are all reported in the output and still return `Ok(())`. Only fatal
/// errors (unreadable workspace, missing/invalid `Cargo.lock`) propagate as
/// `Err`.
fn run_check(
    workspace: &workspace::Workspace,
    check_args: cli::CheckArgs,
    verbose: bool,
    table: bool,
) -> Result<(), String> {
    let options = check::CheckOptions {
        table,
        offline: check_args.offline,
        all: check_args.all,
        stale_days: check_args.stale_days,
        min_publish_age_days: check_args.min_publish_age,
        cache_max_age_days: check_args.cache_max_age,
        verbose,
        ..check::CheckOptions::default()
    };
    check::run(workspace, &options)
}

/// Limit `hoist` to the current directory when it is not the workspace root.
fn hoist_scope<'a>(workspace: &workspace::Workspace, current_dir: &'a Path) -> Option<&'a Path> {
    (current_dir != workspace.root_dir && current_dir.starts_with(&workspace.root_dir))
        .then_some(current_dir)
}

/// Check entries shared by the default (no-command) overview, merging direct
/// dependency updates and direct security advisories into one sorted list.
#[derive(Debug, Clone)]
struct CheckEntry {
    /// Sort priority (lower = more important), matching `check --table`.
    priority: u8,
    /// Crate name.
    name: String,
    /// Locked version.
    version: String,
    /// Semantic color tone.
    tone: Tone,
    /// Text-mode main line.
    text: String,
    /// Text-mode detail line (indented), when any.
    detail: Option<String>,
    /// Table-mode `Warning` cell content.
    warning: String,
}

fn check_priority(kind: SecurityKind) -> u8 {
    match kind {
        SecurityKind::Vulnerability => 0,
        SecurityKind::Unsound => 1,
        SecurityKind::Yanked => 2,
        SecurityKind::Unmaintained => 3,
        SecurityKind::Notice => 4,
    }
}

fn update_priority(row: &DependencyRow) -> u8 {
    if row.current_yanked {
        return 2; // Yanked
    }
    match row.status {
        UpdateStatus::BreakingUpdate => 5,
        UpdateStatus::RequirementUpdate => 6,
        UpdateStatus::CompatibleUpdate => 7,
        UpdateStatus::UpToDate if row.current_stale || row.latest_stale => 8, // Stale
        UpdateStatus::UpToDate => 9,                                          // UpToDate
    }
}

/// Build the sorted list of direct dependency updates and direct security
/// advisories for the default (no-command) overview.
fn build_check_entries(check_report: &check::model::CheckReport) -> Vec<CheckEntry> {
    let mut entries: Vec<CheckEntry> = Vec::new();

    // Direct security advisories (all kinds incl. Unmaintained/Notice).
    for finding in &check_report.security {
        if !finding.direct {
            continue;
        }
        let priority = check_priority(finding.kind);
        let version = finding.version.to_string();
        let body = security_warning_body(finding);
        let label = finding.kind.label();
        let text = if finding.id.is_empty() {
            format!("{} {} [{}]: {}", finding.package, version, label, body)
        } else {
            let id_text = rustsec_advisory_link(&finding.id);
            format!(
                "{} {} [{}] {}: {}",
                finding.package, version, label, id_text, body
            )
        };
        entries.push(CheckEntry {
            priority,
            name: finding.package.clone(),
            version,
            tone: finding.kind.tone(),
            text,
            detail: None,
            warning: if finding.id.is_empty() {
                format!("[{}] {}", label, body)
            } else {
                format!("[{}] {}: {}", label, finding.id, body)
            },
        });
    }

    // Direct dependency update rows (non-quiet and non-stale only).
    for row in &check_report.direct {
        if is_quiet_dependency_row(row) {
            continue;
        }
        // Ignore STALE alerts in the default (no-command) overview;
        // `check` subcommand keeps them unchanged.
        if row.status == UpdateStatus::UpToDate && (row.current_stale || row.latest_stale) {
            continue;
        }
        let priority = update_priority(row);
        let version =
            version_with_requirement(&row.current.to_string(), row.requirement.as_deref());
        let status = display_status_label(row);
        let text = format!("{} {} [{}]", row.name, version, status);
        let detail = {
            let info = dependency_info(row, false);
            if info.is_empty() {
                None
            } else {
                Some(info.join("; "))
            }
        };
        entries.push(CheckEntry {
            priority,
            name: row.name.clone(),
            version,
            tone: row.status_tone(),
            text,
            detail,
            warning: status.to_string(),
        });
    }

    entries.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.version.cmp(&b.version))
    });

    entries
}

/// Render the default (no-command) overview in grouped text mode.
fn report_all_text(
    workspace: &workspace::Workspace,
    unused: &[&workspace::WorkspaceDependency],
    entries: &[CheckEntry],
    plan: &hoist::HoistPlan,
    verbose: bool,
) -> String {
    let mut out = String::new();

    let unused_text = {
        let mut buf = String::new();
        print_unused_to_string(workspace, unused, &mut buf);
        buf
    };
    if !unused_text.is_empty() {
        out.push_str(&unused_text);
        out.push('\n');
    }

    out.push_str("Direct dependency updates and advisories (");
    out.push_str(&entries.len().to_string());
    out.push_str("):\n");
    if entries.is_empty() {
        out.push_str("  none\n");
    } else {
        for entry in entries {
            out.push_str(&format!("  - {}\n", entry.text));
            if let Some(detail) = &entry.detail {
                out.push_str(&format!("      {detail}\n"));
            }
        }
    }

    let mut hoist_buf = String::new();
    print_hoist_plan_to_string(workspace, plan, verbose, &mut hoist_buf);
    if !hoist_buf.is_empty() {
        out.push('\n');
        out.push_str(&hoist_buf);
    }

    out
}

/// Write unused dependencies text into `buf` (like `print_unused` but
/// returning the string instead of printing).
fn print_unused_to_string(
    workspace: &workspace::Workspace,
    unused: &[&workspace::WorkspaceDependency],
    buf: &mut String,
) {
    if unused.is_empty() {
        return;
    }

    buf.push_str(&format!(
        "Unused workspace dependencies ({}):\n",
        unused.len()
    ));
    for dependency in unused {
        let manifest = relative_path(&workspace.manifest_path, &workspace.root_dir);
        buf.push_str(&format!(
            "  - {} ({}:{})\n",
            dependency.name,
            manifest,
            dependency.start_line + 1
        ));
    }
}

/// Write hoist plan text into `buf` (like `print_hoist_plan` but returning
/// the string instead of printing).
fn print_hoist_plan_to_string(
    workspace: &workspace::Workspace,
    plan: &hoist::HoistPlan,
    verbose: bool,
    buf: &mut String,
) {
    if !plan.hoisted.is_empty() {
        buf.push_str(&format!(
            "Hoistable workspace dependencies ({}):\n",
            plan.hoisted.len()
        ));
        for dependency in &plan.hoisted {
            buf.push_str(&format!(
                "  - {} ({}; {} declarations)\n",
                dependency.name, dependency.source, dependency.declarations
            ));
            for manifest in &dependency.manifests {
                buf.push_str(&format!(
                    "      {}\n",
                    relative_path(manifest, &workspace.root_dir)
                ));
            }
        }
    }

    if !plan.enforced.is_empty() {
        if !plan.hoisted.is_empty() {
            buf.push('\n');
        }
        buf.push_str(&format!(
            "Enforced inheritance ({}):\n",
            plan.enforced.len()
        ));
        for dependency in &plan.enforced {
            buf.push_str(&format!(
                "  - {} ({}; {} declarations)\n",
                dependency.name, dependency.source, dependency.declarations
            ));
            for manifest in &dependency.manifests {
                buf.push_str(&format!(
                    "      {}\n",
                    relative_path(manifest, &workspace.root_dir)
                ));
            }
        }
    }

    if !plan.synced.is_empty() {
        if !plan.hoisted.is_empty() || !plan.enforced.is_empty() {
            buf.push('\n');
        }
        buf.push_str(&format!(
            "Nested workspace dependencies to sync ({}):\n",
            plan.synced.len()
        ));
        for dependency in &plan.synced {
            buf.push_str(&format!(
                "  - {} ({}; {} declarations)\n",
                dependency.name, dependency.source, dependency.declarations
            ));
            for workspace_manifest in &dependency.workspaces {
                buf.push_str(&format!(
                    "      from {}\n",
                    relative_path(workspace_manifest, &workspace.root_dir)
                ));
            }
            for manifest in &dependency.manifests {
                buf.push_str(&format!(
                    "      {}\n",
                    relative_path(manifest, &workspace.root_dir)
                ));
            }
        }
    }

    let skipped: Vec<_> = plan.reported_skipped(verbose).collect();
    if !skipped.is_empty() {
        buf.push('\n');
        buf.push_str(&format!("Skipped dependencies ({}):\n", skipped.len()));
        for dependency in skipped {
            buf.push_str(&format!(
                "  - [{}] {}: {}\n",
                conflict_label(dependency.conflict_type),
                dependency.name,
                dependency.reason
            ));
            for info in &dependency.manifests {
                let path = relative_path(&info.path, &workspace.root_dir);
                if info.detail.is_empty() {
                    buf.push_str(&format!("      {path}\n"));
                } else {
                    buf.push_str(&format!("      {path}: {}\n", info.detail));
                }
            }
        }
    }
}

/// Render the unused-dependencies table in table mode: no header, multi-column
/// layout, one dependency name per cell, sorted by name.
fn render_unused_table(
    _workspace: &workspace::Workspace,
    unused: &[&workspace::WorkspaceDependency],
    use_color: bool,
) -> String {
    let mut names: Vec<String> = unused.iter().map(|d| d.name.clone()).collect();
    names.sort();

    if names.is_empty() {
        return String::new();
    }

    let mut table = Table::new();
    check::report::style_table(&mut table, use_color);
    // No header.
    table.set_content_arrangement(ContentArrangement::Disabled);
    for column in table.column_iter_mut() {
        column.set_padding((1, 1));
    }

    // Distribute names across columns to fill terminal width.
    let width = terminal_width();
    let col_count = if width > 80 {
        3
    } else if width > 60 {
        2
    } else {
        1
    };
    let rows = names.len().div_ceil(col_count);
    for r in 0..rows {
        let mut cells: Vec<Cell> = Vec::new();
        for c in 0..col_count {
            let idx = r + c * rows;
            if idx < names.len() {
                cells.push(Cell::new(&names[idx]));
            } else {
                cells.push(Cell::new(""));
            }
        }
        table.add_row(cells);
    }

    format!("{table}\n")
}

/// Render the check table in table mode: Crate / Version / Warning.
fn render_check_table(entries: &[CheckEntry], use_color: bool) -> String {
    if entries.is_empty() {
        return String::new();
    }

    let mut table = Table::new();
    check::report::style_table(&mut table, use_color);
    table.set_header(vec![
        header_cell("Crate", use_color),
        header_cell("Version", use_color),
        header_cell("Warning", use_color),
    ]);

    let version_requirements: Vec<(String, String, String)> = Vec::new();

    for entry in entries {
        let version = table_version_label(&entry.name, &entry.version, &version_requirements);
        table.add_row(vec![
            Cell::new(&entry.name),
            Cell::new(version),
            styled_cell(&entry.warning, entry.tone, use_color),
        ]);
    }

    let table_text = table.to_string();
    let table_text = if use_color {
        hyperlink_rustsec_ids(&table_text)
    } else {
        table_text
    };
    format!("{table_text}\n")
}

/// Render the hoist table in table mode: Dependency / Source / Cnt / Details.
fn render_hoist_table(
    workspace: &workspace::Workspace,
    plan: &hoist::HoistPlan,
    verbose: bool,
    use_color: bool,
) -> String {
    let mut rows: Vec<(String, String, String, String, Tone)> = Vec::new();

    for dependency in &plan.hoisted {
        rows.push((
            dependency.name.clone(),
            source_value_only(&dependency.source),
            dependency.declarations.to_string(),
            manifest_list_relative(workspace, &dependency.manifests).join("\n"),
            Tone::Cyan,
        ));
    }

    for dependency in &plan.enforced {
        rows.push((
            dependency.name.clone(),
            source_value_only(&dependency.source),
            dependency.declarations.to_string(),
            format!(
                "enforced inheritance\n{}",
                manifest_list_relative(workspace, &dependency.manifests).join("\n")
            ),
            Tone::Yellow,
        ));
    }

    for dependency in &plan.synced {
        let mut details = vec!["nested workspace sync".to_string()];
        for workspace_manifest in &dependency.workspaces {
            details.push(format!(
                "from {}",
                relative_path(workspace_manifest, &workspace.root_dir)
            ));
        }
        details.extend(
            dependency
                .manifests
                .iter()
                .map(|manifest| relative_path(manifest, &workspace.root_dir)),
        );
        rows.push((
            dependency.name.clone(),
            source_value_only(&dependency.source),
            dependency.declarations.to_string(),
            details.join("\n"),
            Tone::Green,
        ));
    }

    for dependency in plan.reported_skipped(verbose) {
        let mut details = vec![dependency.reason.clone()];
        for info in &dependency.manifests {
            let path = relative_path(&info.path, &workspace.root_dir);
            if info.detail.is_empty() {
                details.push(path);
            } else {
                let slimmed = details_value_only(&info.detail);
                details.push(format!("{path}: {slimmed}"));
            }
        }
        rows.push((
            dependency.name.clone(),
            conflict_label(dependency.conflict_type).to_string(),
            dependency.manifests.len().to_string(),
            details.join("\n"),
            Tone::Gray,
        ));
    }

    if rows.is_empty() {
        return String::new();
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut table = Table::new();
    check::report::style_table(&mut table, use_color);
    table.set_header(vec![
        header_cell("Dependency", use_color),
        header_cell("Source", use_color),
        header_cell("Cnt", use_color),
        header_cell("Details", use_color),
    ]);

    for (name, source, declarations, details, tone) in rows {
        table.add_row(vec![
            Cell::new(name),
            Cell::new(source),
            Cell::new(declarations),
            styled_cell(details, tone, use_color),
        ]);
    }

    format!("{table}\n")
}

/// Strip `version = `, `path = `, `git = ` etc. prefixes, keeping only the
/// first source value. Handles Debug-style strings such as:
///   `version = "1.0"`
///   `path = "../foo", version = "0.2.0"`
///   `git = "https://...", version = "1.0"`
fn source_value_only(source: &str) -> String {
    let trimmed = source.trim();
    let Some(eq) = trimmed.find('=') else {
        return trimmed.to_string();
    };
    let after_eq = trimmed[eq + 1..].trim();
    // Take only up to the next comma (which separates multiple key-value pairs).
    let value = after_eq.split(',').next().unwrap_or(after_eq).trim();
    // Remove surrounding quotes added by the Debug format.
    value.trim_matches('"').to_string()
}

/// Slim down a Details declaration-detail string such as
/// `default-features = true, version = "2.0.18", path = "../foo"`.
/// Source-related keys (`version`, `path`, `git`, `branch`, `tag`, `rev`)
/// are reduced to their bare value; `default-features = true/false` is kept
/// whole because it is a member-level attribute, not a source definition.
fn details_value_only(detail: &str) -> String {
    detail
        .split(',')
        .map(|part| {
            let part = part.trim();
            if let Some(eq) = part.find('=') {
                let key = part[..eq].trim();
                let value = part[eq + 1..].trim();
                // `default-features` is a member attribute; keep it whole.
                if key == "default-features" {
                    part.to_string()
                } else {
                    value.trim_matches('"').to_string()
                }
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Convert manifest paths to paths relative to the workspace root.
fn manifest_list_relative(workspace: &workspace::Workspace, manifests: &[PathBuf]) -> Vec<String> {
    manifests
        .iter()
        .map(|path| relative_path(path, &workspace.root_dir))
        .collect()
}

/// Make `path` relative to `root`, falling back to the original path display.
fn relative_path(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

/// Detect terminal width for multi-column layout (fallback 80).
fn terminal_width() -> usize {
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() {
        std::env::var("COLUMNS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(80)
    } else {
        80
    }
}

/// Render a table title: bold (when colors enabled) and centered.
fn table_title(title: &str, use_color: bool, width: usize) -> String {
    let visible_len = title.len();
    let padding = width.saturating_sub(visible_len).saturating_div(2);
    let prefix = if use_color { "\x1b[1m" } else { "" };
    let suffix = if use_color { "\x1b[0m" } else { "" };
    format!("{}{prefix}{title}{suffix}\n", " ".repeat(padding))
}

/// Render the default (no-command) overview in table mode: three tables.
/// Returns the rendered string (each table only when non-empty).
fn report_all_table(
    workspace: &workspace::Workspace,
    unused: &[&workspace::WorkspaceDependency],
    entries: &[CheckEntry],
    plan: &hoist::HoistPlan,
    verbose: bool,
    use_color: bool,
) -> String {
    let mut out = String::new();
    let width = terminal_width();

    let unused_table = render_unused_table(workspace, unused, use_color);
    if !unused_table.is_empty() {
        out.push_str(&table_title(
            "Unused workspace dependencies",
            use_color,
            width,
        ));
        out.push_str(&unused_table);
        out.push('\n');
    }

    let check_table = render_check_table(entries, use_color);
    if !check_table.is_empty() {
        out.push_str(&table_title(
            "Direct dependency updates and advisories",
            use_color,
            width,
        ));
        out.push_str(&check_table);
        out.push('\n');
    }

    let hoist_table = render_hoist_table(workspace, plan, verbose, use_color);
    if !hoist_table.is_empty() {
        out.push_str(&table_title(
            "Hoistable workspace dependencies",
            use_color,
            width,
        ));
        out.push_str(&hoist_table);
        out.push('\n');
    }

    out
}

fn report_all(workspace: &workspace::Workspace, verbose: bool, table: bool) -> Result<(), String> {
    let unused = workspace.unused_dependencies()?;
    let plan = hoist::plan(workspace)?;

    // Build the check report (direct deps only, `all = false`).
    let options = check::CheckOptions {
        table,
        offline: false,
        all: false,
        stale_days: 365,
        min_publish_age_days: None,
        cache_max_age_days: 7,
        verbose,
        progress: true,
        ..check::CheckOptions::default()
    };
    let check_report = check::build_report(workspace, &options)?;
    let entries = build_check_entries(&check_report);

    if table {
        let use_color = color_enabled();
        let rendered = report_all_table(workspace, &unused, &entries, &plan, verbose, use_color);
        print!("{rendered}");
    } else {
        let rendered = report_all_text(workspace, &unused, &entries, &plan, verbose);
        print!("{rendered}");
    }

    let has_unused = !unused.is_empty();
    let has_compatible_update = entries.iter().any(|e| e.priority == 7); // CompatibleUpdate
    let has_hoistable = !plan.hoisted.is_empty() || !plan.synced.is_empty();
    let has_filtered_check = has_filtered_check_items(&check_report);

    if has_unused || has_compatible_update || has_hoistable || has_filtered_check {
        println!();
        if has_unused {
            println!("Run `cargo undep clean --fix` to remove unused dependencies.");
        }
        if has_compatible_update {
            println!("Run `cargo update` to apply compatible updates.");
        }
        if has_hoistable {
            println!("Run `cargo undep hoist --fix` to hoist dependencies.");
        }
        if has_filtered_check {
            println!("Run `cargo undep check` for full check report.");
        }
    }

    Ok(())
}

/// Whether the default (no-command) overview omitted any check items
/// compared to a full `cargo undep check` report.
fn has_filtered_check_items(report: &check::model::CheckReport) -> bool {
    if !report.transitive.is_empty() {
        return true;
    }
    if !report.license_findings.is_empty() {
        return true;
    }
    if !report.license_changes.is_empty() {
        return true;
    }
    if report.security.iter().any(|f| !f.direct) {
        return true;
    }
    if !report.skipped.is_empty() {
        return true;
    }
    if !report.notices.is_empty() {
        return true;
    }
    false
}

fn run_clean(
    workspace: &workspace::Workspace,
    fix: bool,
    build: bool,
    allow_dirty: bool,
    manifest_path: &Path,
) -> Result<(), String> {
    let unused = workspace.unused_dependencies()?;
    print_unused(workspace, &unused);

    if unused.is_empty() {
        return Ok(());
    }

    if !fix {
        println!();
        println!("Run `cargo undep clean --fix` to remove them.");
        return Ok(());
    }

    ensure_git_safety(workspace, allow_dirty)?;

    let cleaned = cleaner::remove_dependencies(&workspace.manifest_text, &unused);
    let manifest_rel = relative_path(&workspace.manifest_path, &workspace.root_dir);
    fs::write(&workspace.manifest_path, cleaned)
        .map_err(|error| format!("failed to write {manifest_rel}: {error}"))?;

    println!();
    println!(
        "Removed {} unused workspace dependencies from {manifest_rel}.",
        unused.len(),
    );

    if build {
        run_cargo_build(manifest_path)?;
    }

    Ok(())
}

fn run_hoist(
    workspace: &workspace::Workspace,
    fix: bool,
    build: bool,
    allow_dirty: bool,
    manifest_path: &Path,
    scope: Option<&Path>,
    verbose: bool,
) -> Result<(), String> {
    let plan = hoist::plan_scoped(workspace, scope)?;
    print_hoist_plan(workspace, &plan, verbose);

    if !fix {
        if !plan.changes.is_empty() {
            println!();
            println!("Run `cargo undep hoist --fix` to apply these changes.");
        }
        return Ok(());
    }

    if plan.is_empty() {
        return Ok(());
    }

    ensure_git_safety(workspace, allow_dirty)?;

    for change in &plan.changes {
        let path_rel = relative_path(&change.path, &workspace.root_dir);
        fs::write(&change.path, &change.contents)
            .map_err(|error| format!("failed to write {path_rel}: {error}"))?;
    }

    println!();
    if plan.synced.is_empty() {
        println!(
            "Updated {} files and hoisted {} workspace dependencies.",
            plan.changes.len(),
            plan.hoisted.len()
        );
    } else {
        println!(
            "Updated {} files and hoisted {} workspace dependencies ({} synced from nested workspaces).",
            plan.changes.len(),
            plan.hoisted.len(),
            plan.synced.len()
        );
    }

    if build && !plan.changes.is_empty() {
        run_cargo_build(manifest_path)?;
    }

    Ok(())
}

fn run_sort(
    workspace: &workspace::Workspace,
    fix: bool,
    build: bool,
    allow_dirty: bool,
    manifest_path: &Path,
) -> Result<(), String> {
    let plan = sort::plan(workspace)?;

    if plan.changes.is_empty() {
        println!("No dependency tables need sorting or merging.");
        return Ok(());
    }

    println!("Cargo.toml files to update ({}):", plan.changes.len());
    for change in &plan.changes {
        println!("  - {}", relative_path(&change.path, &workspace.root_dir));
    }

    if !fix {
        println!();
        println!("Run `cargo undep sort --fix` to apply these changes.");
        return Ok(());
    }

    ensure_manifest_git_safety(workspace, allow_dirty)?;

    let mut updated = BTreeSet::new();
    for change in &plan.changes {
        let path_rel = relative_path(&change.path, &workspace.root_dir);
        fs::write(&change.path, &change.contents)
            .map_err(|error| format!("failed to write {path_rel}: {error}"))?;
        updated.insert(change.path.clone());
    }

    if plan.merged > 0 {
        // The first pass wrote the merged manifest, which makes it valid TOML
        // again. Reload it and re-plan so `cargo metadata` can supply crate
        // categories; otherwise every dependency would stay in `misc`.
        let reloaded = workspace::Workspace::load_for_sort(manifest_path)?;
        let sorted = sort::plan(&reloaded)?;
        for change in &sorted.changes {
            let path_rel = relative_path(&change.path, &workspace.root_dir);
            fs::write(&change.path, &change.contents)
                .map_err(|error| format!("failed to write {path_rel}: {error}"))?;
            updated.insert(change.path.clone());
        }
    }

    println!();
    println!("Updated {} Cargo.toml files.", updated.len());
    if plan.merged > 0 {
        println!("Merged {} duplicate workspace dependencies.", plan.merged);
    }

    if build {
        run_cargo_build(manifest_path)?;
    }

    Ok(())
}

fn run_cargo_build(manifest_path: &Path) -> Result<(), String> {
    let workspace_root = manifest_path.parent().ok_or("manifest has no parent")?;
    println!();
    println!("Running `cargo build --all-targets` to verify...");
    let status = Command::new("cargo")
        .args(["build", "--all-targets"])
        .current_dir(workspace_root)
        .status()
        .map_err(|e| format!("failed to run cargo build: {e}"))?;
    if !status.success() {
        return Err("cargo build failed".to_string());
    }
    println!("Build successful.");
    Ok(())
}

fn print_unused(workspace: &workspace::Workspace, unused: &[&workspace::WorkspaceDependency]) {
    if unused.is_empty() {
        println!("No unused workspace dependencies found.");
        return;
    }

    println!("Unused workspace dependencies ({}):", unused.len());
    for dependency in unused {
        let manifest = relative_path(&workspace.manifest_path, &workspace.root_dir);
        println!(
            "  - {} ({}:{})",
            dependency.name,
            manifest,
            dependency.start_line + 1
        );
    }
}

fn print_hoist_plan(workspace: &workspace::Workspace, plan: &hoist::HoistPlan, verbose: bool) {
    if !plan.hoisted.is_empty() {
        println!("Hoistable workspace dependencies ({}):", plan.hoisted.len());
        for dependency in &plan.hoisted {
            println!(
                "  - {} ({}; {} declarations)",
                dependency.name, dependency.source, dependency.declarations
            );
            for manifest in &dependency.manifests {
                println!("      {}", relative_path(manifest, &workspace.root_dir));
            }
        }
    }

    if !plan.enforced.is_empty() {
        if !plan.hoisted.is_empty() {
            println!();
        }
        println!("Enforced inheritance ({}):", plan.enforced.len());
        for dependency in &plan.enforced {
            println!(
                "  - {} ({}; {} declarations)",
                dependency.name, dependency.source, dependency.declarations
            );
            for manifest in &dependency.manifests {
                println!("      {}", relative_path(manifest, &workspace.root_dir));
            }
        }
    }

    if !plan.synced.is_empty() {
        if !plan.hoisted.is_empty() || !plan.enforced.is_empty() {
            println!();
        }
        println!(
            "Nested workspace dependencies to sync ({}):",
            plan.synced.len()
        );
        for dependency in &plan.synced {
            println!(
                "  - {} ({}; {} declarations)",
                dependency.name, dependency.source, dependency.declarations
            );
            for workspace_manifest in &dependency.workspaces {
                println!(
                    "      from {}",
                    relative_path(workspace_manifest, &workspace.root_dir)
                );
            }
            for manifest in &dependency.manifests {
                println!("      {}", relative_path(manifest, &workspace.root_dir));
            }
        }
    }

    let skipped: Vec<_> = plan.reported_skipped(verbose).collect();
    if !skipped.is_empty() {
        println!();
        println!("Skipped dependencies ({}):", skipped.len());
        for dependency in skipped {
            println!(
                "  - [{}] {}: {}",
                conflict_label(dependency.conflict_type),
                dependency.name,
                dependency.reason
            );
            for info in &dependency.manifests {
                let path = relative_path(&info.path, &workspace.root_dir);
                if info.detail.is_empty() {
                    println!("      {path}");
                } else {
                    println!("      {path}: {}", info.detail);
                }
            }
        }
    }
}

fn conflict_label(conflict_type: hoist::ConflictType) -> &'static str {
    match conflict_type {
        hoist::ConflictType::VersionConflict => "version conflict",
        hoist::ConflictType::DefaultFeaturesConflict => "default-features conflict",
        hoist::ConflictType::CustomRegistry => "custom registry",
        hoist::ConflictType::AmbiguousSource => "ambiguous source",
        hoist::ConflictType::MissingSource => "missing source",
        hoist::ConflictType::PackageConflict => "package conflict",
        hoist::ConflictType::PathConflict => "path conflict",
        hoist::ConflictType::GitConflict => "git conflict",
        hoist::ConflictType::SourceTypeConflict => "source type conflict",
        hoist::ConflictType::PartialVersion => "partial version",
        hoist::ConflictType::HoistDisabled => "hoist disabled",
        hoist::ConflictType::DefinitionConflict => "definition conflict",
        hoist::ConflictType::MissingWorkspaceSource => "missing workspace source",
    }
}

/// Enforce the git safety policy for destructive `--fix` runs.
///
/// Unless `--allow-dirty` is supplied, the workspace must be in a git work tree
/// with no uncommitted changes. Missing git is treated as unsafe.
fn ensure_git_safety(workspace: &workspace::Workspace, allow_dirty: bool) -> Result<(), String> {
    if !git::is_available() {
        if allow_dirty {
            eprintln!(
                "warning: git was not found; skipping dirty check because --allow-dirty was supplied."
            );
            return Ok(());
        }
        return Err(
            "git was not found. Re-run with --allow-dirty to modify files without git safety checks."
                .to_string(),
        );
    }

    if !git::is_work_tree(&workspace.root_dir)? {
        if allow_dirty {
            eprintln!(
                "warning: the workspace is not inside a git repository; skipping dirty check because --allow-dirty was supplied."
            );
            return Ok(());
        }
        return Err(
            "the workspace is not inside a git repository. Re-run with --allow-dirty to modify files without git safety checks."
                .to_string(),
        );
    }

    if git::is_dirty(&workspace.root_dir)? {
        if allow_dirty {
            return Ok(());
        }
        return Err(
            "the git working tree has uncommitted changes. Commit or stash them, or re-run with --allow-dirty."
                .to_string(),
        );
    }

    Ok(())
}

/// Enforce git safety for `sort --fix`.
///
/// Sorting only rewrites Cargo.toml files, so only uncommitted changes to a
/// Cargo.toml block the operation. Other dirty files are unrelated.
fn ensure_manifest_git_safety(
    workspace: &workspace::Workspace,
    allow_dirty: bool,
) -> Result<(), String> {
    if !git::is_available() {
        if allow_dirty {
            eprintln!(
                "warning: git was not found; skipping dirty check because --allow-dirty was supplied."
            );
            return Ok(());
        }
        return Err(
            "git was not found. Re-run with --allow-dirty to modify files without git safety checks."
                .to_string(),
        );
    }

    if !git::is_work_tree(&workspace.root_dir)? {
        if allow_dirty {
            eprintln!(
                "warning: the workspace is not inside a git repository; skipping dirty check because --allow-dirty was supplied."
            );
            return Ok(());
        }
        return Err(
            "the workspace is not inside a git repository. Re-run with --allow-dirty to modify files without git safety checks."
                .to_string(),
        );
    }

    let dirty_manifests = git::modified_manifests(&workspace.root_dir)?;
    if dirty_manifests.is_empty() {
        return Ok(());
    }

    if allow_dirty {
        return Ok(());
    }

    Err(format!(
        "these Cargo.toml files have uncommitted changes: {}. Commit or stash them, or re-run with --allow-dirty.",
        dirty_manifests.join(", ")
    ))
}

#[cfg(test)]
mod overview_tests {
    use super::*;
    use check::model::{DependencyRow, SecurityFinding, SecurityKind, Tone, UpdateStatus};
    use semver::Version as SemVersion;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn fixture_workspace(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "cargo-undep-overview-{}-{count}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        write(
            &root.join("Cargo.toml"),
            r#"[workspace]
members = ["a", "b"]
resolver = "2"

[workspace.dependencies]
unused = "1"
"#,
        );
        write(
            &root.join("a/Cargo.toml"),
            r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
shared = "1"
"#,
        );
        write(
            &root.join("b/Cargo.toml"),
            r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
shared = "1"
"#,
        );
        root
    }

    fn make_entry(priority: u8, name: &str, version: &str, tone: Tone) -> CheckEntry {
        CheckEntry {
            priority,
            name: name.to_string(),
            version: version.to_string(),
            tone,
            text: format!("{} {} [TEST]", name, version),
            detail: None,
            warning: format!("[TEST] {name} {version}"),
        }
    }

    fn make_hoist_plan() -> hoist::HoistPlan {
        hoist::HoistPlan {
            hoisted: vec![hoist::HoistedDependency {
                name: "anyhow".to_string(),
                source: "version = \"1.0\"".to_string(),
                declarations: 3,
                manifests: vec![PathBuf::from("/path/to/a/Cargo.toml")],
            }],
            enforced: vec![],
            synced: vec![],
            skipped: vec![],
            changes: vec![],
        }
    }

    fn strip_ansi(text: &str) -> String {
        let mut result = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for next in chars.by_ref() {
                        if next == 'm' {
                            break;
                        }
                    }
                }
            } else {
                result.push(ch);
            }
        }
        result
    }

    #[test]
    fn report_all_text_has_three_sections_in_order() {
        let root = fixture_workspace("text-order");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused = workspace.unused_dependencies().unwrap();
        let plan = make_hoist_plan();
        let entries = vec![make_entry(7, "demo", "1.0.0", Tone::Cyan)];

        let text = report_all_text(&workspace, &unused, &entries, &plan, false);

        // Section order: clean -> check -> hoist.
        let unused_pos = text.find("Unused workspace dependencies").unwrap();
        let check_pos = text
            .find("Direct dependency updates and advisories")
            .unwrap();
        let hoist_pos = text.find("Hoistable workspace dependencies").unwrap();
        assert!(unused_pos < check_pos);
        assert!(check_pos < hoist_pos);

        // Check section contains the compatible update.
        assert!(text.contains("demo 1.0.0 [TEST]"));
        assert!(text.contains("Hoistable workspace dependencies (1):"));
        assert!(text.contains("anyhow"));
    }

    #[test]
    fn report_all_text_omits_empty_unused_message_and_duplicate_names() {
        let root = fixture_workspace("text-no-unused");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused: Vec<&workspace::WorkspaceDependency> = Vec::new();
        let plan = hoist::HoistPlan {
            hoisted: vec![],
            enforced: vec![],
            synced: vec![],
            skipped: vec![],
            changes: vec![],
        };
        let entries = vec![make_entry(7, "demo", "1.0.0", Tone::Cyan)];

        let text = report_all_text(&workspace, &unused, &entries, &plan, false);

        assert!(!text.contains("No unused workspace dependencies found"));
        assert!(text.starts_with("Direct dependency updates and advisories (1):\n"));
        assert!(text.contains("  - demo 1.0.0 [TEST]\n"));
        assert!(!text.contains("demo demo"));
        assert!(!text.ends_with("\n\n"));
    }

    #[test]
    fn report_all_text_empty_check_section_shows_none() {
        let root = fixture_workspace("empty-check");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused = workspace.unused_dependencies().unwrap();
        let plan = make_hoist_plan();
        let entries: Vec<CheckEntry> = Vec::new();

        let text = report_all_text(&workspace, &unused, &entries, &plan, false);

        let check_pos = text
            .find("Direct dependency updates and advisories (0):")
            .unwrap();
        let none_pos = text[check_pos..].find("  none").unwrap();
        assert!(check_pos + none_pos < text.len());
    }

    #[test]
    fn report_all_table_has_three_tables_in_order() {
        let root = fixture_workspace("table-order");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused = workspace.unused_dependencies().unwrap();
        let plan = make_hoist_plan();
        let entries = vec![
            make_entry(0, "vuln", "1.0.0", Tone::RedBold),
            make_entry(7, "demo", "1.0.0", Tone::Cyan),
        ];

        let table = report_all_table(&workspace, &unused, &entries, &plan, false, false);
        let stripped = strip_ansi(&table);

        // Table order: Unused -> Direct dependency updates -> Hoistable.
        let t1 = stripped.find("Unused workspace dependencies").unwrap();
        let t2 = stripped
            .find("Direct dependency updates and advisories")
            .unwrap();
        let t3 = stripped.find("Hoistable workspace dependencies").unwrap();
        assert!(t1 < t2);
        assert!(t2 < t3);

        // Unused table: no header, one name per cell.
        let unused_section = &stripped[t1..t2];
        assert!(!unused_section.contains("Kind"));
        assert!(!unused_section.contains("Dependency"));
        assert!(!unused_section.contains("Source"));
        assert!(unused_section.contains("unused"));

        // Check table: Crate / Version / Warning.
        let check_section = &stripped[t2..t3];
        assert!(check_section.contains("Crate"));
        assert!(check_section.contains("Version"));
        assert!(check_section.contains("Warning"));
        assert!(check_section.contains("vuln"));
        assert!(check_section.contains("demo"));

        // Hoist table: Dependency / Source / Cnt / Details.
        let hoist_section = &stripped[t3..];
        assert!(hoist_section.contains("Dependency"));
        assert!(hoist_section.contains("Source"));
        assert!(hoist_section.contains("Cnt"));
        assert!(hoist_section.contains("Details"));
        assert!(hoist_section.contains("anyhow"));
    }

    #[test]
    fn report_all_table_hyperlinks_rustsec_ids_when_color_enabled() {
        let root = fixture_workspace("table-link");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused = workspace.unused_dependencies().unwrap();
        let plan = make_hoist_plan();
        let mut entry = make_entry(0, "vuln", "1.0.0", Tone::RedBold);
        entry.warning =
            "[VULNERABILITY] RUSTSEC-2026-0192: Demo vulnerability [direct]".to_string();

        let table = report_all_table(&workspace, &unused, &[entry], &plan, false, true);
        assert!(table.contains(
            "\x1b]8;;https://rustsec.org/advisories/RUSTSEC-2026-0192.html\x1b\\RUSTSEC-2026-0192\x1b]8;;\x1b\\"
        ));
    }

    #[test]
    fn report_all_table_unused_no_header_and_names_only() {
        let root = fixture_workspace("unused-only");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused = workspace.unused_dependencies().unwrap();
        let plan = hoist::HoistPlan {
            hoisted: vec![],
            enforced: vec![],
            synced: vec![],
            skipped: vec![],
            changes: vec![],
        };
        let entries: Vec<CheckEntry> = Vec::new();

        let table = report_all_table(&workspace, &unused, &entries, &plan, false, false);
        let stripped = strip_ansi(&table);

        // Only the Unused table should appear (check and hoist are empty).
        let unused_pos = stripped.find("Unused workspace dependencies").unwrap();
        assert!(stripped.find("Direct dependency updates").is_none());
        assert!(stripped.find("Hoistable workspace").is_none());

        // No header row.
        let section = &stripped[unused_pos..];
        assert!(!section.contains("Kind"));
        assert!(!section.contains("Dependency"));
        assert!(!section.contains("Source"));
        assert!(!section.contains("Cnt"));
        assert!(!section.contains("Details"));

        // Only dependency names, no versions or paths.
        assert!(section.contains("unused"));
        assert!(!section.contains("1.0"));
        assert!(!section.contains(".toml"));
    }

    #[test]
    fn report_all_table_empty_all_shows_nothing() {
        let root = fixture_workspace("all-empty");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused: Vec<&workspace::WorkspaceDependency> = Vec::new();
        let plan = hoist::HoistPlan {
            hoisted: vec![],
            enforced: vec![],
            synced: vec![],
            skipped: vec![],
            changes: vec![],
        };
        let entries: Vec<CheckEntry> = Vec::new();

        let table = report_all_table(&workspace, &unused, &entries, &plan, false, false);
        assert!(table.is_empty());
    }

    #[test]
    fn build_check_entries_sorts_by_priority() {
        let report = check::model::CheckReport {
            manifest_path: PathBuf::from("/tmp/Cargo.toml"),
            include_transitive: false,
            offline: true,
            cache_snapshot_age_secs: None,
            cache_max_age_days: 7,
            stale_days: 365,
            project_msrv: None,
            advisory_db: check::model::AdvisoryDbStatus::Loaded {
                path: PathBuf::from("/tmp/cache/advisory-db"),
                refreshed: false,
                warning: None,
            },
            security: vec![
                SecurityFinding {
                    kind: SecurityKind::Unmaintained,
                    id: "RUSTSEC-2024-0002".to_string(),
                    package: "old-crate".to_string(),
                    version: SemVersion::new(0, 1, 0),
                    title: "select a non-yanked version".to_string(),
                    patched: Vec::new(),
                    direct: true,
                },
                SecurityFinding {
                    kind: SecurityKind::Vulnerability,
                    id: "RUSTSEC-2024-0001".to_string(),
                    package: "vuln-crate".to_string(),
                    version: SemVersion::new(1, 0, 0),
                    title: "Demo vulnerability".to_string(),
                    patched: vec![">= 1.2.0".to_string()],
                    direct: true,
                },
            ],
            license_findings: Vec::new(),
            license_changes: Vec::new(),
            direct: vec![DependencyRow {
                name: "demo-upd".to_string(),
                current: SemVersion::new(1, 0, 0),
                requirement: Some("^1.0".to_string()),
                members: vec![],
                status: UpdateStatus::CompatibleUpdate,
                latest_compatible: Some(SemVersion::new(1, 2, 0)),
                latest_overall: Some(SemVersion::new(2, 0, 0)),
                current_age_days: Some(100),
                latest_compatible_age_days: Some(30),
                latest_age_days: Some(10),
                current_stale: false,
                latest_stale: false,
                current_yanked: false,
                prerelease_only: None,
                msrv_issues: Vec::new(),
                notes: Vec::new(),
            }],
            transitive: Vec::new(),
            notices: Vec::new(),
            skipped: Vec::new(),
            packages_checked: 1,
            cache_dir: PathBuf::from("/tmp/cache"),
        };

        let entries = build_check_entries(&report);

        // Vulnerability (0) before Unmaintained (3) before CompatibleUpdate (7).
        assert_eq!(entries[0].priority, 0);
        assert_eq!(entries[0].name, "vuln-crate");
        assert_eq!(
            entries[0].text,
            "vuln-crate 1.0.0 [VULNERABILITY] [RUSTSEC-2024-0001](https://rustsec.org/advisories/RUSTSEC-2024-0001.html): Demo vulnerability (patched: >= 1.2.0) [direct]"
        );
        assert_eq!(entries[1].priority, 3);
        assert_eq!(entries[1].name, "old-crate");
        assert_eq!(entries[2].priority, 7);
        assert_eq!(entries[2].name, "demo-upd");

        // Non-direct security findings are excluded.
        assert!(!entries.iter().any(|e| e.name == "transitive-crate"));
    }

    #[test]
    fn build_check_entries_excludes_non_direct_and_non_update() {
        let report = check::model::CheckReport {
            manifest_path: PathBuf::from("/tmp/Cargo.toml"),
            include_transitive: false,
            offline: true,
            cache_snapshot_age_secs: None,
            cache_max_age_days: 7,
            stale_days: 365,
            project_msrv: None,
            advisory_db: check::model::AdvisoryDbStatus::Loaded {
                path: PathBuf::from("/tmp/cache/advisory-db"),
                refreshed: false,
                warning: None,
            },
            security: vec![SecurityFinding {
                kind: SecurityKind::Vulnerability,
                id: "RUSTSEC-2024-0001".to_string(),
                package: "indirect-vuln".to_string(),
                version: SemVersion::new(1, 0, 0),
                title: "Demo vulnerability".to_string(),
                patched: vec![],
                direct: false, // not direct -> excluded
            }],
            license_findings: Vec::new(),
            license_changes: Vec::new(),
            direct: vec![DependencyRow {
                name: "fresh-crate".to_string(),
                current: SemVersion::new(1, 0, 0),
                requirement: None,
                members: vec![],
                status: UpdateStatus::UpToDate,
                latest_compatible: Some(SemVersion::new(1, 0, 0)),
                latest_overall: Some(SemVersion::new(1, 0, 0)),
                current_age_days: Some(10),
                latest_compatible_age_days: Some(10),
                latest_age_days: Some(10),
                current_stale: false,
                latest_stale: false,
                current_yanked: false,
                prerelease_only: None,
                msrv_issues: Vec::new(),
                notes: Vec::new(),
            }],
            transitive: Vec::new(),
            notices: Vec::new(),
            skipped: Vec::new(),
            packages_checked: 1,
            cache_dir: PathBuf::from("/tmp/cache"),
        };

        let entries = build_check_entries(&report);
        assert!(entries.is_empty());
    }

    #[test]
    fn hoist_text_and_table_include_synced_dependencies() {
        let root = fixture_workspace("synced-report");
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let plan = hoist::HoistPlan {
            hoisted: vec![],
            enforced: vec![],
            synced: vec![hoist::SyncedDependency {
                name: "anyhow".to_string(),
                source: "version = \"1.0\"".to_string(),
                declarations: 2,
                manifests: vec![root.join("deps/sub/a/Cargo.toml")],
                workspaces: vec![root.join("deps/sub/Cargo.toml")],
            }],
            skipped: vec![],
            changes: vec![],
        };

        let mut text = String::new();
        print_hoist_plan_to_string(&workspace, &plan, false, &mut text);
        assert!(text.contains("Nested workspace dependencies to sync (1):"));
        assert!(text.contains("  - anyhow (version = \"1.0\"; 2 declarations)"));
        assert!(text.contains("      from deps/sub/Cargo.toml"));
        assert!(text.contains("      deps/sub/a/Cargo.toml"));

        let table = strip_ansi(&render_hoist_table(&workspace, &plan, false, false));
        assert!(table.contains("anyhow"));
        assert!(table.contains("nested workspace sync"));
        assert!(table.contains("from deps/sub/Cargo.toml"));
        assert!(table.contains("deps/sub/a/Cargo.toml"));

        assert_eq!(
            conflict_label(hoist::ConflictType::DefinitionConflict),
            "definition conflict"
        );
        assert_eq!(
            conflict_label(hoist::ConflictType::MissingWorkspaceSource),
            "missing workspace source"
        );
    }

    #[test]
    fn fix_hoist_conflict_writes_no_files() {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "cargo-undep-hoist-conflict-{}-{count}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let root_manifest = "[workspace]\nmembers = [\"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\nserde = \"1.0\"\n";
        let member_manifest = "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n";
        write(&root.join("Cargo.toml"), root_manifest);
        write(
            &root.join("deps/sub/Cargo.toml"),
            "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = \"2.0\"\n",
        );
        write(&root.join("deps/sub/a/Cargo.toml"), member_manifest);

        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let error = run_hoist(
            &workspace,
            true,
            false,
            true,
            &workspace.manifest_path,
            None,
            false,
        )
        .unwrap_err();

        assert!(error.contains("serde"));
        assert_eq!(
            fs::read_to_string(root.join("Cargo.toml")).unwrap(),
            root_manifest
        );
        assert_eq!(
            fs::read_to_string(root.join("deps/sub/a/Cargo.toml")).unwrap(),
            member_manifest
        );
    }
}
