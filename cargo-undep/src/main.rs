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

use comfy_table::{Cell, Table};

use check::model::Tone;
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

fn report_all(workspace: &workspace::Workspace, verbose: bool, table: bool) -> Result<(), String> {
    let unused = workspace.unused_dependencies()?;
    let plan = hoist::plan(workspace)?;

    if table {
        let use_color = check::report::color_enabled();
        print!(
            "{}",
            render_all_table(workspace, &unused, &plan, verbose, use_color)
        );
    } else {
        print_unused(workspace, &unused);
        print_hoist_plan(&plan, verbose);
    }

    if !unused.is_empty()
        || !plan.hoisted.is_empty()
        || plan.reported_skipped(verbose).next().is_some()
    {
        println!();
        println!(
            "Run `cargo undep clean --fix` to remove unused dependencies or `cargo undep hoist --fix` to hoist dependencies."
        );
    }

    Ok(())
}

/// Render the no-command summary (unused workspace dependencies and hoist
/// plan) as a single compact, optionally colored table.
fn render_all_table(
    workspace: &workspace::Workspace,
    unused: &[&workspace::WorkspaceDependency],
    plan: &hoist::HoistPlan,
    verbose: bool,
    use_color: bool,
) -> String {
    let mut table = Table::new();
    check::report::style_table(&mut table, use_color);
    table.set_header(vec![
        check::report::header_cell("Kind", use_color),
        check::report::header_cell("Dependency", use_color),
        check::report::header_cell("Source", use_color),
        check::report::header_cell("Declarations", use_color),
        check::report::header_cell("Details", use_color),
    ]);

    let mut row_count = 0;
    let mut add_row = |kind: &str,
                       tone: Tone,
                       dependency: String,
                       source: String,
                       declarations: String,
                       details: String| {
        table.add_row(vec![
            check::report::styled_cell(kind, tone, use_color),
            Cell::new(dependency),
            Cell::new(source),
            Cell::new(declarations),
            check::report::styled_cell(details, tone, use_color),
        ]);
        row_count += 1;
    };

    for dependency in unused {
        add_row(
            "UNUSED",
            Tone::RedBold,
            dependency.name.clone(),
            "-".to_string(),
            "-".to_string(),
            format!(
                "{}:{}",
                workspace.manifest_path.display(),
                dependency.start_line + 1
            ),
        );
    }

    for dependency in &plan.hoisted {
        add_row(
            "HOISTABLE",
            Tone::Cyan,
            dependency.name.clone(),
            dependency.source.clone(),
            dependency.declarations.to_string(),
            dependency
                .manifests
                .iter()
                .map(|manifest| manifest.display().to_string())
                .collect::<Vec<_>>()
                .join("; "),
        );
    }

    for dependency in &plan.enforced {
        add_row(
            "ENFORCED",
            Tone::Yellow,
            dependency.name.clone(),
            dependency.source.clone(),
            dependency.declarations.to_string(),
            dependency
                .manifests
                .iter()
                .map(|manifest| manifest.display().to_string())
                .collect::<Vec<_>>()
                .join("; "),
        );
    }

    for dependency in plan.reported_skipped(verbose) {
        let mut details = vec![dependency.reason.clone()];
        for info in &dependency.manifests {
            if info.detail.is_empty() {
                details.push(info.path.display().to_string());
            } else {
                details.push(format!("{}: {}", info.path.display(), info.detail));
            }
        }
        add_row(
            "SKIPPED",
            Tone::Gray,
            dependency.name.clone(),
            conflict_label(dependency.conflict_type).to_string(),
            dependency.manifests.len().to_string(),
            details.join("; "),
        );
    }

    if row_count == 0 {
        table.add_row(vec![
            check::report::styled_cell("OK", Tone::Green, use_color),
            Cell::new("-"),
            Cell::new("-"),
            Cell::new("-"),
            Cell::new("no unused or hoistable workspace dependencies"),
        ]);
    }

    format!("{table}\n")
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
    fs::write(&workspace.manifest_path, cleaned).map_err(|error| {
        format!(
            "failed to write {}: {error}",
            workspace.manifest_path.display()
        )
    })?;

    println!();
    println!(
        "Removed {} unused workspace dependencies from {}.",
        unused.len(),
        workspace.manifest_path.display()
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
    print_hoist_plan(&plan, verbose);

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
        fs::write(&change.path, &change.contents)
            .map_err(|error| format!("failed to write {}: {error}", change.path.display()))?;
    }

    println!();
    println!(
        "Updated {} files and hoisted {} workspace dependencies.",
        plan.changes.len(),
        plan.hoisted.len()
    );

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
        println!("  - {}", change.path.display());
    }

    if !fix {
        println!();
        println!("Run `cargo undep sort --fix` to apply these changes.");
        return Ok(());
    }

    ensure_manifest_git_safety(workspace, allow_dirty)?;

    let mut updated = BTreeSet::new();
    write_sort_changes(&plan.changes, &mut updated)?;

    if plan.merged > 0 {
        // The first pass wrote the merged manifest, which makes it valid TOML
        // again. Reload it and re-plan so `cargo metadata` can supply crate
        // categories; otherwise every dependency would stay in `misc`.
        let reloaded = workspace::Workspace::load_for_sort(manifest_path)?;
        let sorted = sort::plan(&reloaded)?;
        write_sort_changes(&sorted.changes, &mut updated)?;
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

/// Write planned sort changes and record every file that was touched.
fn write_sort_changes(
    changes: &[sort::FileChange],
    updated: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    for change in changes {
        fs::write(&change.path, &change.contents)
            .map_err(|error| format!("failed to write {}: {error}", change.path.display()))?;
        updated.insert(change.path.clone());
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
        println!(
            "  - {} ({}:{})",
            dependency.name,
            workspace.manifest_path.display(),
            dependency.start_line + 1
        );
    }
}

fn print_hoist_plan(plan: &hoist::HoistPlan, verbose: bool) {
    if !plan.hoisted.is_empty() {
        println!("Hoistable workspace dependencies ({}):", plan.hoisted.len());
        for dependency in &plan.hoisted {
            println!(
                "  - {} ({}; {} declarations)",
                dependency.name, dependency.source, dependency.declarations
            );
            for manifest in &dependency.manifests {
                println!("      {}", manifest.display());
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
                println!("      {}", manifest.display());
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
                if info.detail.is_empty() {
                    println!("      {}", info.path.display());
                } else {
                    println!("      {}: {}", info.path.display(), info.detail);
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

    fn render_at(root: &Path, use_color: bool) -> String {
        let workspace = workspace::Workspace::load(&root.join("Cargo.toml")).unwrap();
        let unused = workspace.unused_dependencies().unwrap();
        let plan = hoist::plan(&workspace).unwrap();
        render_all_table(&workspace, &unused, &plan, false, use_color)
    }

    fn render(use_color: bool) -> String {
        let root = fixture_workspace(if use_color { "color" } else { "plain" });
        render_at(&root, use_color)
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
    fn no_command_table_lists_unused_and_hoistable_entries() {
        let table = render(false);
        assert!(!table.contains('\x1b'));
        assert!(table.contains("UNUSED"));
        assert!(table.contains("HOISTABLE"));
        assert!(table.contains("unused"));
        assert!(table.contains("shared"));
        for ch in ['│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼', '+', '|'] {
            assert!(
                !table.contains(ch),
                "table contains border character {ch:?}"
            );
        }
        let lines: Vec<&str> = table.lines().collect();
        let separators: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty()
                    && trimmed.chars().all(|ch| ch == '─' || ch == ' ')
                    && trimmed.contains('─')
            })
            .collect();
        assert_eq!(separators.len(), 1);
        let header_index = lines
            .iter()
            .position(|line| line.contains("Dependency") && line.contains("Details"))
            .unwrap();
        let separator_index = lines
            .iter()
            .position(|line| separators.contains(line))
            .unwrap();
        assert_eq!(separator_index, header_index + 1);
    }

    #[test]
    fn no_command_table_colors_only_when_enabled_and_keeps_labels() {
        let root = fixture_workspace("colored-plain");
        let colored = render_at(&root, true);
        let plain = render_at(&root, false);
        // crossterm emits 256-color sequences for cell colors and bold for the
        // UNUSED label; text labels remain in both colored and plain modes.
        assert!(colored.contains("\x1b[1m"));
        assert!(colored.contains("\x1b[38;5;9m"));
        assert!(colored.contains("UNUSED"));
        assert!(colored.contains("\x1b[38;5;14m"));
        assert!(colored.contains("HOISTABLE"));
        assert_eq!(strip_ansi(&colored), plain);
        assert!(plain.contains("UNUSED"));
        assert!(plain.contains("HOISTABLE"));
    }
}
