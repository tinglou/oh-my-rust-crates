use super::*;
use crate::workspace::normalize_path;
use std::sync::atomic::{AtomicUsize, Ordering};

fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "cargo-undep-hoist-test-{}-{count}-{name}",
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

fn workspace(root: &Path) -> Workspace {
    Workspace::load(&root.join("Cargo.toml")).unwrap()
}

fn changed<'a>(plan: &'a HoistPlan, path: &Path) -> &'a str {
    plan.changes
        .iter()
        .find(|change| change.path == path)
        .map(|change| change.contents.as_str())
        .unwrap_or_else(|| panic!("no change for {}", path.display()))
}

fn changed_ending<'a>(plan: &'a HoistPlan, suffix: &str) -> &'a str {
    plan.changes
        .iter()
        .find(|change| {
            change
                .path
                .to_string_lossy()
                .replace('\\', "/")
                .ends_with(suffix)
        })
        .map(|change| change.contents.as_str())
        .unwrap_or_else(|| panic!("no change ending with {suffix}"))
}

#[test]
fn hoists_compatible_versions_and_preserves_member_attributes() {
    let root = temp_dir("basic");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
serde = { version = "1.0", features = ["derive"], optional = true }
helper = { path = "../helper", version = "0.1" }
"#,
    );
    write(
        &root.join("b/Cargo.toml"),
        r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
serde = { version = "1.2" }
"#,
    );
    write(
        &root.join("helper/Cargo.toml"),
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.hoisted.len(), 2);
    assert!(plan.skipped.is_empty());

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"serde = "1.2""#));
    assert!(root_text.contains(r#"helper = { path = "helper", version = "0.1" }"#));

    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(
        a_text.contains(r#"serde = { workspace = true, features = ["derive"], optional = true }"#)
    );
    assert!(a_text.contains("helper = { workspace = true }"));

    let b_text = changed_ending(&plan, "b/Cargo.toml");
    assert!(b_text.contains("serde = { workspace = true }"));
}

#[test]
fn skips_mixed_default_features() {
    let root = temp_dir("mixed-default-features");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
serde = { version = "1", default-features = false }
"#,
    );
    write(
        &root.join("b/Cargo.toml"),
        r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
serde = "1"
"#,
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.hoisted.is_empty());
    assert!(plan.changes.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "serde");
    assert_eq!(
        plan.skipped[0].conflict_type,
        ConflictType::DefaultFeaturesConflict
    );
    assert!(plan.skipped[0].reason.contains("default-features"));
}

#[test]
fn hoists_matching_default_features_false() {
    let root = temp_dir("default-features-false");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
helper = { path = "../helper", version = "0.1", default-features = false }
"#,
    );
    write(
        &root.join("b/Cargo.toml"),
        r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
helper = { path = "../helper", version = "0.1", default-features = false }
"#,
    );
    write(
        &root.join("helper/Cargo.toml"),
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.hoisted.len(), 1);
    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(
        root_text
            .contains(r#"helper = { path = "helper", version = "0.1", default-features = false }"#)
    );
    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(a_text.contains("helper = { workspace = true, default-features = false }"));
}

#[test]
fn skips_incompatible_versions() {
    let root = temp_dir("incompatible-versions");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nthiserror = \"1.0.26\"\n",
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nthiserror = \"2.0.18\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.hoisted.is_empty());
    assert!(plan.changes.is_empty());
    assert_eq!(plan.skipped[0].name, "thiserror");
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::VersionConflict);
    assert!(plan.skipped[0].reason.contains("incompatible version"));
}

#[test]
fn enforces_inheritance_for_dependencies_already_in_workspace() {
    let root = temp_dir("already-declared");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nanyhow = \"1\"\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nanyhow = \"1\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.hoisted.is_empty());
    assert_eq!(plan.enforced.len(), 1);
    assert_eq!(plan.enforced[0].name, "anyhow");
    assert!(!plan.changes.is_empty()); // member rewritten to workspace = true
    assert!(plan.skipped.is_empty());
}

#[test]
fn hoists_target_specific_dependencies() {
    let root = temp_dir("target-dependencies");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[target.'cfg(unix)'.dependencies]
libc = "0.2"
"#,
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nlibc = \"0.2.150\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.hoisted.len(), 1);
    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"libc = "0.2.150""#));
    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(a_text.contains("[target.'cfg(unix)'.dependencies]"));
    assert!(a_text.contains("libc = { workspace = true }"));
}

#[test]
fn preserves_comments() {
    let root = temp_dir("comments");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\n# keep me\nexisting = \"1\"\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
# keep this comment
new-dep = "1"
"#,
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains("# keep me"));
    assert!(root_text.contains("existing = \"1\""));
    assert!(root_text.contains("new-dep = \"1\""));

    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(a_text.contains("# keep this comment"));
    assert!(a_text.contains("new-dep = { workspace = true }"));
}

#[test]
fn skips_dependencies_with_hoist_opt_out_comment() {
    let root = temp_dir("hoist-opt-out");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
serde = "1" # hoist = false, category = parsing
anyhow = "1" # hoist = no
thiserror = "1" # category = parsing, hoist = skip
tracing = "0.1" # hoist = true
"#,
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    // A single opt-out disables hoisting for the dependency in every member.
    assert_eq!(plan.hoisted.len(), 1);
    assert_eq!(plan.hoisted[0].name, "tracing");

    let skipped: Vec<&str> = plan
        .skipped
        .iter()
        .map(|dependency| dependency.name.as_str())
        .collect();
    assert_eq!(skipped, ["anyhow", "serde", "thiserror"]);
    assert_eq!(plan.reported_skipped(false).count(), 0);
    assert_eq!(plan.reported_skipped(true).count(), 3);
    assert!(
        plan.skipped
            .iter()
            .all(|dependency| dependency.conflict_type == ConflictType::HoistDisabled)
    );

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"tracing = "0.1""#));
    assert!(!root_text.contains("serde ="));

    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(a_text.contains(r#"serde = "1" # hoist = false, category = parsing"#));
    assert!(a_text.contains(r#"anyhow = "1" # hoist = no"#));
    assert!(a_text.contains(r#"thiserror = "1" # category = parsing, hoist = skip"#));
    assert!(a_text.contains("tracing = { workspace = true }"));

    assert!(!plan.changes.iter().any(|change| {
        change
            .path
            .to_string_lossy()
            .replace('\\', "/")
            .ends_with("b/Cargo.toml")
    }));
}

#[test]
fn reports_real_conflicts_even_when_a_member_opts_out() {
    let root = temp_dir("hoist-opt-out-conflict");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\" # hoist = false\n",
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
    );
    write(
        &root.join("c/Cargo.toml"),
        "[package]\nname = \"c\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"2\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.hoisted.is_empty());
    assert!(plan.changes.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "serde");
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::VersionConflict);
    assert!(plan.skipped[0].reason.contains("incompatible version"));
    assert_eq!(plan.reported_skipped(false).count(), 1);
    assert_eq!(plan.reported_skipped(true).count(), 1);
}

#[test]
fn scopes_hoist_to_current_directory() {
    let root = temp_dir("scoped");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nanyhow = \"1\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan_scoped(&workspace, Some(&root.join("a"))).unwrap();

    assert_eq!(plan.hoisted.len(), 1);
    assert_eq!(plan.hoisted[0].name, "serde");
    assert!(
        plan.changes
            .iter()
            .all(|change| !change.path.ends_with("b/Cargo.toml"))
    );

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"serde = "1""#));
    assert!(!root_text.contains("anyhow"));
    assert!(changed_ending(&plan, "a/Cargo.toml").contains("serde = { workspace = true }"));
}

#[test]
fn hoists_package_aliases_and_git_sources() {
    let root = temp_dir("git-alias");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
foo = { package = "bar", git = "https://example.com/bar", rev = "abc123", version = "0.1" }
"#,
    );
    write(
        &root.join("b/Cargo.toml"),
        r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
foo = { package = "bar", git = "https://example.com/bar", rev = "abc123", version = "0.1.5" }
"#,
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.hoisted.len(), 1);
    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(
            r#"foo = { package = "bar", git = "https://example.com/bar", rev = "abc123", version = "0.1.5" }"#
        ));
    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(a_text.contains("foo = { workspace = true }"));
}

#[test]
fn preserves_crlf_line_endings() {
    let root = temp_dir("crlf");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\r\nmembers = [\"a\"]\r\n\r\n[workspace.dependencies]\r\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\r\nname = \"a\"\r\nversion = \"0.1.0\"\r\n\r\n[dependencies]\r\nanyhow = \"1\"\r\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains("\r\n"));
    assert!(!root_text.replace("\r\n", "").contains('\n'));

    let a_text = changed_ending(&plan, "a/Cargo.toml");
    assert!(a_text.contains("\r\n"));
    assert!(!a_text.replace("\r\n", "").contains('\n'));
}

#[test]
fn skips_custom_registry() {
    let root = temp_dir("custom-registry");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nprivate = { version = \"1\", registry = \"my-registry\" }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.hoisted.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "private");
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::CustomRegistry);
}

#[test]
fn skips_ambiguous_path_and_git_source() {
    let root = temp_dir("ambiguous-source");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nfoo = { path = \"../foo\", git = \"https://example.com/foo\" }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "foo");
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::AmbiguousSource);
}

#[test]
fn skips_different_paths_and_reports_each_manifest() {
    let root = temp_dir("different-paths");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nhelper = { path = \"../helper-a\" }\n",
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nhelper = { path = \"../helper-b\" }\n",
    );
    write(
        &root.join("helper-a/Cargo.toml"),
        "[package]\nname = \"helper-a\"\nversion = \"0.1.0\"\n",
    );
    write(
        &root.join("helper-b/Cargo.toml"),
        "[package]\nname = \"helper-b\"\nversion = \"0.1.0\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::PathConflict);

    let manifests: Vec<String> = plan.skipped[0]
        .manifests
        .iter()
        .map(|info| info.path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert!(manifests.iter().any(|path| path.ends_with("a/Cargo.toml")));
    assert!(manifests.iter().any(|path| path.ends_with("b/Cargo.toml")));
}

#[test]
fn skips_partial_version() {
    let root = temp_dir("partial-version");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nhelper = { path = \"../helper\", version = \"0.1\" }\n",
    );
    write(
        &root.join("b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nhelper = { path = \"../helper\" }\n",
    );
    write(
        &root.join("helper/Cargo.toml"),
        "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "helper");
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::PartialVersion);
}

#[test]
fn merges_simple_version_requirements_conservatively() {
    assert_eq!(merge_versions("1.0.102", "1"), Some("1.0.102".to_string()));
    assert_eq!(merge_versions("1.2", "1.3.1"), Some("1.3.1".to_string()));
    assert_eq!(merge_versions("0.2", "0.2.5"), Some("0.2.5".to_string()));
    assert_eq!(merge_versions("2.0", "1.0"), None);
    assert_eq!(merge_versions("0.2", "0.3"), None);
    assert_eq!(merge_versions("0.0.1", "0.0.2"), None);
    assert_eq!(merge_versions("=1.0", "1.0"), None);
    assert_eq!(merge_versions("*", "1.0"), Some("1.0".to_string()));
}

#[test]
fn syncs_nested_workspace_dependencies_and_relocates_paths() {
    let root = temp_dir("nested-sync");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"deps/sub/a\", \"deps/sub/crates/b\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        r#"[workspace]
members = ["a", "crates/b"]

[workspace.dependencies]
serde = { version = "1.0", features = ["derive"] }
local = { path = "./a", version = "0.1" }
deep = { path = "crates/b" }
gitdep = { git = "https://example.com/x", branch = "main", package = "real-git" }
"#,
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
serde = { workspace = true }
local = { workspace = true }

[dev-dependencies]
gitdep = { workspace = true }

[target.'cfg(unix)'.dependencies]
deep = { workspace = true }
"#,
    );
    write(
        &root.join("deps/sub/crates/b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    let names: Vec<&str> = plan.synced.iter().map(|dep| dep.name.as_str()).collect();
    assert_eq!(names, vec!["deep", "gitdep", "local", "serde"]);
    assert!(plan.hoisted.is_empty());
    assert!(plan.enforced.is_empty());
    assert!(plan.skipped.is_empty());
    assert_eq!(plan.changes.len(), 1);
    assert_eq!(plan.changes[0].path, workspace.manifest_path);

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"serde = { version = "1.0", features = ["derive"] }"#));
    assert!(root_text.contains(r#"local = { path = "deps/sub/a", version = "0.1" }"#));
    assert!(root_text.contains(r#"deep = { path = "deps/sub/crates/b" }"#));
    assert!(root_text.contains(
        r#"gitdep = { package = "real-git", git = "https://example.com/x", branch = "main" }"#
    ));

    let serde = plan.synced.iter().find(|dep| dep.name == "serde").unwrap();
    assert_eq!(serde.declarations, 2);
    assert_eq!(serde.manifests.len(), 2);
    assert_eq!(
        serde.workspaces,
        vec![normalize_path(&root.join("deps/sub/Cargo.toml"))]
    );

    write(&workspace.manifest_path, root_text);
    let reloaded = self::workspace(&root);
    let second = super::plan(&reloaded).unwrap();
    assert!(second.synced.is_empty());
    assert!(second.changes.is_empty());
}

#[test]
fn uses_nearest_nested_workspace_and_normalizes_parent_paths() {
    let root = temp_dir("nested-nearest");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/outer/inner/crates/m\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("deps/outer/Cargo.toml"),
        r#"[workspace]
members = ["inner"]

[workspace.dependencies]
outerdep = "1"
shared = "1.5"
pathdep = { path = "./outer-only" }
"#,
    );
    write(
        &root.join("deps/outer/inner/Cargo.toml"),
        r#"[workspace]
members = ["crates/m"]

[workspace.dependencies]
outerdep = "2"
pathdep = { path = "../shared-crate" }
"#,
    );
    write(
        &root.join("deps/outer/inner/crates/m/Cargo.toml"),
        r#"[package]
name = "m"
version = "0.1.0"

[dependencies]
outerdep = { workspace = true }
shared = { workspace = true }
pathdep = { workspace = true }
"#,
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    let names: Vec<&str> = plan.synced.iter().map(|dep| dep.name.as_str()).collect();
    assert_eq!(names, vec!["outerdep", "pathdep", "shared"]);
    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"outerdep = "2""#));
    assert!(root_text.contains(r#"shared = "1.5""#));
    assert!(root_text.contains(r#"pathdep = { path = "deps/outer/shared-crate" }"#));
}

#[test]
fn preserves_parent_definition_when_nested_source_is_compatible() {
    let root = temp_dir("nested-parent-compatible");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\nserde = \"1.0\"\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = \"1.5\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.synced.is_empty());
    assert!(plan.skipped.is_empty());
    assert!(plan.changes.is_empty());
}

#[test]
fn preserves_parent_definition_when_nested_source_type_differs() {
    let root = temp_dir("nested-parent-source-type");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\nshared = { path = \"deps/shared\" }\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nshared = { git = \"https://example.com/shared\" }\nanyhow = \"1\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nshared = { workspace = true }\nanyhow = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.synced.len(), 1);
    assert_eq!(plan.synced[0].name, "anyhow");
    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"shared = { path = "deps/shared" }"#));
    assert!(root_text.contains(r#"anyhow = "1""#));
    assert!(!root_text.contains("https://example.com/shared"));
}

#[test]
fn rejects_incompatible_parent_and_nested_definition() {
    let root = temp_dir("nested-parent-conflict");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\nserde = \"1.0\"\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = \"2.0\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let error = plan(&workspace).err().unwrap().replace('\\', "/");

    assert!(error.contains("serde"));
    assert!(error.contains("1.0"));
    assert!(error.contains("2.0"));
    assert!(error.contains("deps/sub/Cargo.toml"));
    assert!(error.contains("deps/sub/a/Cargo.toml"));
}

#[test]
fn rejects_conflicting_nested_version_sources() {
    let root = temp_dir("nested-version-conflict");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/one/a\", \"deps/two/b\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("deps/one/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = \"1.0\"\n",
    );
    write(
        &root.join("deps/one/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );
    write(
        &root.join("deps/two/Cargo.toml"),
        "[workspace]\nmembers = [\"b\"]\n\n[workspace.dependencies]\nserde = \"2.0\"\n",
    );
    write(
        &root.join("deps/two/b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let error = plan(&workspace).err().unwrap().replace('\\', "/");

    assert!(error.contains("serde"));
    assert!(error.contains("1.0"));
    assert!(error.contains("2.0"));
    assert!(error.contains("deps/one/Cargo.toml"));
    assert!(error.contains("deps/two/Cargo.toml"));
    assert!(error.contains("deps/one/a/Cargo.toml"));
    assert!(error.contains("deps/two/b/Cargo.toml"));
}

#[test]
fn rejects_conflicting_nested_path_sources() {
    let root = temp_dir("nested-path-conflict");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/one/a\", \"deps/two/b\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("deps/one/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nlocal = { path = \"./x\" }\n",
    );
    write(
        &root.join("deps/one/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nlocal = { workspace = true }\n",
    );
    write(
        &root.join("deps/two/Cargo.toml"),
        "[workspace]\nmembers = [\"b\"]\n\n[workspace.dependencies]\nlocal = { path = \"./y\" }\n",
    );
    write(
        &root.join("deps/two/b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nlocal = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let error = plan(&workspace).err().unwrap().replace('\\', "/");

    assert!(error.contains("local"));
    assert!(error.contains("deps/one/x"));
    assert!(error.contains("deps/two/y"));
}

#[test]
fn merges_compatible_nested_definitions() {
    let root = temp_dir("nested-merge");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/one/a\", \"deps/two/b\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("deps/one/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = { version = \"1.0\", default-features = false, features = [\"std\"] }\n",
    );
    write(
        &root.join("deps/one/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );
    write(
        &root.join("deps/two/Cargo.toml"),
        "[workspace]\nmembers = [\"b\"]\n\n[workspace.dependencies]\nserde = { version = \"1.2\", default-features = false, features = [\"alloc\", \"std\"] }\n",
    );
    write(
        &root.join("deps/two/b/Cargo.toml"),
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.synced.len(), 1);
    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(
        r#"serde = { version = "1.2", features = ["alloc", "std"], default-features = false }"#
    ));
}

#[test]
fn reports_missing_nested_workspace_source_as_skipped() {
    let root = temp_dir("nested-missing");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nfoo = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.synced.is_empty());
    assert!(plan.changes.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "foo");
    assert_eq!(
        plan.skipped[0].conflict_type,
        ConflictType::MissingWorkspaceSource
    );
    assert!(
        plan.skipped[0].manifests[0]
            .path
            .to_string_lossy()
            .replace('\\', "/")
            .ends_with("deps/sub/a/Cargo.toml")
    );
}

#[test]
fn hoists_explicit_member_and_compatible_nested_source() {
    let root = temp_dir("nested-explicit-compatible");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1.0\"\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = \"1.5\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert_eq!(plan.hoisted.len(), 1);
    assert_eq!(plan.hoisted[0].name, "serde");
    assert!(plan.synced.is_empty());
    assert!(plan.skipped.is_empty());
    assert_eq!(plan.changes.len(), 2);
    assert!(changed(&plan, &workspace.manifest_path).contains(r#"serde = "1.5""#));
    assert!(changed_ending(&plan, "app/Cargo.toml").contains("serde = { workspace = true }"));
    assert!(
        plan.changes
            .iter()
            .all(|change| !change.path.ends_with("deps/sub/a/Cargo.toml"))
    );
}

#[test]
fn skips_explicit_member_conflicting_with_nested_source() {
    let root = temp_dir("nested-explicit-conflict");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"2.0\"\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nserde = \"1.0\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    assert!(plan.hoisted.is_empty());
    assert!(plan.synced.is_empty());
    assert!(plan.changes.is_empty());
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].name, "serde");
    assert_eq!(plan.skipped[0].conflict_type, ConflictType::VersionConflict);
}

#[test]
fn scoped_nested_sync_writes_parent_manifest() {
    let root = temp_dir("nested-scoped");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"deps/sub/a\"]\nexclude = [\"deps\"]\n\n[workspace.dependencies]\n",
    );
    write(
        &root.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nanyhow = \"1\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nanyhow = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan_scoped(&workspace, Some(&root.join("deps/sub/a"))).unwrap();

    assert_eq!(plan.synced.len(), 1);
    assert_eq!(plan.synced[0].name, "anyhow");
    assert_eq!(plan.changes.len(), 1);
    assert_eq!(plan.changes[0].path, workspace.manifest_path);
    assert!(changed(&plan, &workspace.manifest_path).contains(r#"anyhow = "1""#));
}

#[test]
fn preserves_crlf_when_syncing_nested_dependencies() {
    let root = temp_dir("nested-crlf");
    write(
        &root.join("Cargo.toml"),
        "[workspace]\r\nmembers = [\"deps/sub/a\"]\r\nexclude = [\"deps\"]\r\n\r\n[workspace.dependencies]\r\n",
    );
    write(
        &root.join("deps/sub/Cargo.toml"),
        "[workspace]\nmembers = [\"a\"]\n\n[workspace.dependencies]\nanyhow = \"1\"\n",
    );
    write(
        &root.join("deps/sub/a/Cargo.toml"),
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nanyhow = { workspace = true }\n",
    );

    let workspace = workspace(&root);
    let plan = plan(&workspace).unwrap();

    let root_text = changed(&plan, &workspace.manifest_path);
    assert!(root_text.contains(r#"anyhow = "1""#));
    assert!(root_text.contains("\r\n"));
    assert!(!root_text.replace("\r\n", "").contains('\n'));
}
