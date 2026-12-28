mod merge;
mod nested;
mod parse;
mod render;
#[cfg(test)]
mod tests;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Table};

use crate::text::restore_line_endings;
use crate::workspace::Workspace;

use parse::{
    ParseResult, dependency_item_mut, parse_declaration, rewrite_member_dependency,
    visit_dependency_entries,
};
use render::{declaration_detail, describe_source, relative_path, workspace_item_for};

pub(crate) use merge::merge_versions;

pub struct HoistPlan {
    /// Dependencies that can be hoisted to the workspace level.
    pub hoisted: Vec<HoistedDependency>,
    /// Dependencies already in `[workspace.dependencies]` whose members will be
    /// rewritten to use `workspace = true`.
    pub enforced: Vec<HoistedDependency>,
    /// Dependencies copied into `[workspace.dependencies]` from a nested
    /// workspace's `[workspace.dependencies]`.
    pub synced: Vec<SyncedDependency>,
    /// Dependencies that could not be hoisted due to conflicts.
    pub skipped: Vec<SkippedDependency>,
    /// Files that need to be rewritten.
    pub changes: Vec<FileChange>,
}

impl HoistPlan {
    /// Returns `true` if the plan has no changes to apply.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Skipped dependencies that should be listed for the given verbosity.
    ///
    /// A dependency skipped only because a member opted out of hoisting is
    /// hidden by default and shown with `--verbose`. Any other skip reason is
    /// always listed.
    pub fn reported_skipped(&self, verbose: bool) -> impl Iterator<Item = &SkippedDependency> {
        self.skipped.iter().filter(move |dependency| {
            verbose || dependency.conflict_type != ConflictType::HoistDisabled
        })
    }
}

pub struct HoistedDependency {
    /// The dependency name (key).
    pub name: String,
    /// A human-readable description of the source (version, path, or git).
    pub source: String,
    /// Number of member crates declaring this dependency.
    pub declarations: usize,
    /// Manifest paths of the member crates declaring this dependency.
    pub manifests: Vec<PathBuf>,
}

pub struct SyncedDependency {
    /// The dependency name (key).
    pub name: String,
    /// A human-readable description of the source in parent-workspace
    /// coordinates.
    pub source: String,
    /// Number of inherited member declarations using this dependency.
    pub declarations: usize,
    /// Manifest paths of the member crates inheriting this dependency.
    pub manifests: Vec<PathBuf>,
    /// Manifest paths of the nested workspaces that provided the source.
    pub workspaces: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct SkippedManifestInfo {
    /// Relative path to the Cargo.toml.
    pub path: PathBuf,
    /// The specific value in this manifest related to the conflict.
    pub detail: String,
}

pub struct SkippedDependency {
    /// The dependency name.
    pub name: String,
    /// Explanation of why it was skipped.
    pub reason: String,
    /// The type of conflict that caused the skip.
    pub conflict_type: ConflictType,
    /// Per-manifest information for each declaration.
    pub manifests: Vec<SkippedManifestInfo>,
}

/// The reason a dependency could not be hoisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictType {
    /// Incompatible version requirements across members.
    VersionConflict,
    /// Mixed `default-features` values across members.
    DefaultFeaturesConflict,
    /// Custom registry is not supported.
    CustomRegistry,
    /// Both path and git are specified on the same dependency.
    AmbiguousSource,
    /// No version, path, or git source specified.
    MissingSource,
    /// Conflicting package names across members.
    PackageConflict,
    /// Different path values across members.
    PathConflict,
    /// Different git sources across members.
    GitConflict,
    /// Conflicting source types (e.g., version vs path).
    SourceTypeConflict,
    /// Version is specified by only some declarations.
    PartialVersion,
    /// A member's trailing comment opts the dependency out of hoisting.
    HoistDisabled,
    /// Extra dependency definition fields conflict between nested workspaces.
    DefinitionConflict,
    /// A nested member inherits a dependency with no source in the parent or
    /// any nested workspace.
    MissingWorkspaceSource,
}

/// A typed conflict: its category plus a human-readable explanation.
#[derive(Debug, Clone)]
pub(crate) struct Conflict {
    pub conflict_type: ConflictType,
    pub reason: String,
}

impl Conflict {
    pub(crate) fn new(conflict_type: ConflictType, reason: impl Into<String>) -> Self {
        Self {
            conflict_type,
            reason: reason.into(),
        }
    }
}

/// A file modification to be applied.
pub struct FileChange {
    /// Path to the file to modify.
    pub path: PathBuf,
    /// New file contents.
    pub contents: String,
}

/// Compute a hoisting plan for the entire workspace.
pub fn plan(workspace: &Workspace) -> Result<HoistPlan, String> {
    plan_scoped(workspace, None)
}

/// Compute a hoisting plan scoped to a specific directory.
pub fn plan_scoped(workspace: &Workspace, scope: Option<&Path>) -> Result<HoistPlan, String> {
    let members = match scope {
        Some(scope) => workspace.members_in_scope(scope),
        None => workspace.member_manifests.clone(),
    };
    let mut documents = load_documents(workspace, &members)?;
    let root_names: BTreeSet<String> = workspace
        .dependencies
        .iter()
        .map(|dependency| dependency.name.clone())
        .collect();

    let mut groups: BTreeMap<String, Result<merge::Group, Conflict>> = BTreeMap::new();
    let mut skipped: BTreeMap<String, Conflict> = BTreeMap::new();
    let mut disabled: BTreeMap<String, Conflict> = BTreeMap::new();
    let mut skipped_details: BTreeMap<String, Vec<(PathBuf, String)>> = BTreeMap::new();
    let mut modified = BTreeSet::new();

    for manifest in &members {
        let Some((_, document)) = documents.get(manifest) else {
            continue;
        };
        let manifest_dir = manifest.parent().unwrap_or(&workspace.root_dir);

        visit_dependency_entries(
            document,
            |target, section, name, item| match parse_declaration(
                manifest,
                manifest_dir,
                target,
                section,
                name,
                item,
            ) {
                ParseResult::Declaration(declaration) => {
                    let detail = declaration_detail(&declaration, &workspace.root_dir);
                    skipped_details
                        .entry(name.to_string())
                        .or_default()
                        .push((manifest.clone(), detail));

                    let declaration = *declaration;
                    match groups.entry(name.to_string()) {
                        Entry::Vacant(entry) => {
                            entry.insert(Ok(merge::Group::new(name.to_string(), declaration)));
                        }
                        Entry::Occupied(mut entry) => {
                            if let Ok(group) = entry.get_mut()
                                && let Err(conflict) = group.merge(&declaration)
                            {
                                let _ = entry.insert(Err(conflict));
                            }
                        }
                    }
                }
                ParseResult::Inherited => {}
                ParseResult::Skip(conflict) => {
                    let detail = if conflict.conflict_type == ConflictType::HoistDisabled {
                        String::new()
                    } else {
                        conflict.reason.clone()
                    };
                    skipped_details
                        .entry(name.to_string())
                        .or_default()
                        .push((manifest.clone(), detail));
                    if conflict.conflict_type == ConflictType::HoistDisabled {
                        disabled.entry(name.to_string()).or_insert(conflict);
                    } else {
                        skipped.entry(name.to_string()).or_insert(conflict);
                    }
                }
            },
        );
    }

    let nested = nested::resolve(workspace, &members, &documents, &root_names)?;
    for resolved in nested.resolved {
        let name = resolved.name.clone();
        let detail = describe_source(&resolved.def.source, &workspace.root_dir);
        for workspace_manifest in &resolved.workspaces {
            skipped_details
                .entry(name.clone())
                .or_default()
                .push((workspace_manifest.clone(), detail.clone()));
        }

        if root_names.contains(&name) {
            continue;
        }

        if let Entry::Occupied(mut entry) = groups.entry(name.clone()) {
            let merge_result = match entry.get_mut() {
                Ok(group) => group.merge_workspace_def(&resolved.def),
                Err(_) => continue,
            };
            match merge_result {
                Ok(()) => {
                    if let Ok(group) = entry.get_mut() {
                        group.attach_nested(
                            &resolved.members,
                            &resolved.workspaces,
                            resolved.declarations,
                        );
                    }
                }
                Err(conflict) => {
                    let _ = entry.insert(Err(conflict));
                }
            }
        } else {
            let mut group = merge::Group::from_nested(name, &resolved.def);
            group.attach_nested(
                &resolved.members,
                &resolved.workspaces,
                resolved.declarations,
            );
            groups.insert(resolved.name, Ok(group));
        }
    }
    for missing in nested.missing {
        skipped_details
            .entry(missing.name.clone())
            .or_default()
            .push((
                missing.member,
                "workspace = true (no source found)".to_string(),
            ));
        skipped.entry(missing.name).or_insert_with(|| {
            Conflict::new(
                ConflictType::MissingWorkspaceSource,
                "workspace dependency has no source in the parent or nested workspaces",
            )
        });
    }

    let mut hoisted_groups = Vec::new();
    let mut synced_groups = Vec::new();
    let mut enforced_groups = Vec::new();
    for (name, group) in groups {
        if skipped.contains_key(&name) {
            continue;
        }
        let disabled = disabled.contains_key(&name);

        if root_names.contains(&name) {
            match group {
                Ok(group) if !disabled => enforced_groups.push(group),
                Ok(_) => {}
                Err(conflict) => {
                    skipped.insert(name, conflict);
                }
            }
        } else {
            match group {
                Ok(_) if disabled => {}
                Ok(group) if group.default_features_conflict => {
                    skipped.insert(
                        name,
                        Conflict::new(
                            ConflictType::DefaultFeaturesConflict,
                            "mixed default-features",
                        ),
                    );
                }
                Ok(group) if group.declarations.is_empty() => synced_groups.push(group),
                Ok(group) => hoisted_groups.push(group),
                Err(conflict) => {
                    skipped.insert(name, conflict);
                }
            }
        }
    }

    if !hoisted_groups.is_empty() || !synced_groups.is_empty() {
        modified.insert(workspace.manifest_path.clone());
        let root_document = documents
            .get_mut(&workspace.manifest_path)
            .ok_or_else(|| {
                format!(
                    "failed to load workspace manifest {}",
                    workspace.manifest_path.display()
                )
            })?
            .1
            .as_table_mut();

        let workspace_item = root_document
            .entry("workspace")
            .or_insert_with(|| Item::Table(Table::new()));
        let workspace_table = workspace_item.as_table_like_mut().ok_or_else(|| {
            format!(
                "{} contains a non-table [workspace] entry",
                workspace.manifest_path.display()
            )
        })?;

        let dependencies_item = workspace_table
            .entry("dependencies")
            .or_insert_with(|| Item::Table(Table::new()));
        let dependencies_table = dependencies_item.as_table_like_mut().ok_or_else(|| {
            format!(
                "{} contains a non-table [workspace.dependencies] entry",
                workspace.manifest_path.display()
            )
        })?;

        let mut new_groups: Vec<&merge::Group> =
            hoisted_groups.iter().chain(synced_groups.iter()).collect();
        new_groups.sort_by(|left, right| left.name.cmp(&right.name));
        for group in new_groups {
            let _ = dependencies_table
                .insert(&group.name, workspace_item_for(group, &workspace.root_dir));
        }
    }

    for group in &enforced_groups {
        for declaration in &group.declarations {
            modified.insert(declaration.location.manifest.clone());
            let document = documents
                .get_mut(&declaration.location.manifest)
                .ok_or_else(|| {
                    format!("failed to load {}", declaration.location.manifest.display())
                })?
                .1
                .as_table_mut();
            let item = dependency_item_mut(document, &declaration.location).ok_or_else(|| {
                format!(
                    "failed to locate dependency `{}` in {}",
                    declaration.location.name,
                    declaration.location.manifest.display()
                )
            })?;
            rewrite_member_dependency(item)?;
        }
    }

    for group in &hoisted_groups {
        for declaration in &group.declarations {
            modified.insert(declaration.location.manifest.clone());
            let document = documents
                .get_mut(&declaration.location.manifest)
                .ok_or_else(|| {
                    format!("failed to load {}", declaration.location.manifest.display())
                })?
                .1
                .as_table_mut();
            let item = dependency_item_mut(document, &declaration.location).ok_or_else(|| {
                format!(
                    "failed to locate dependency `{}` in {}",
                    declaration.location.name,
                    declaration.location.manifest.display()
                )
            })?;
            rewrite_member_dependency(item)?;
        }
    }

    let changes = documents
        .into_iter()
        .filter_map(|(path, (original, document))| {
            if !modified.contains(&path) {
                return None;
            }
            let contents = restore_line_endings(&original, document.to_string());
            (contents != original).then_some(FileChange { path, contents })
        })
        .collect();

    let hoisted = hoisted_groups
        .iter()
        .map(|group| HoistedDependency {
            name: group.name.clone(),
            source: describe_source(&group.source, &workspace.root_dir),
            declarations: group.declarations.len(),
            manifests: group
                .declarations
                .iter()
                .map(|declaration| declaration.location.manifest.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        })
        .collect();

    for (name, conflict) in disabled {
        skipped.entry(name).or_insert(conflict);
    }

    let skipped: Vec<SkippedDependency> = skipped
        .into_iter()
        .map(|(name, conflict)| {
            let manifests = skipped_details
                .remove(&name)
                .unwrap_or_default()
                .into_iter()
                .map(|(path, detail)| SkippedManifestInfo {
                    path: relative_path(&path, &workspace.root_dir),
                    detail,
                })
                .collect();
            SkippedDependency {
                name,
                reason: conflict.reason,
                conflict_type: conflict.conflict_type,
                manifests,
            }
        })
        .collect();

    let synced = synced_groups
        .iter()
        .map(|group| SyncedDependency {
            name: group.name.clone(),
            source: describe_source(&group.source, &workspace.root_dir),
            declarations: group.nested_declarations,
            manifests: group.nested_members.iter().cloned().collect(),
            workspaces: group.nested_origins.iter().cloned().collect(),
        })
        .collect();

    Ok(HoistPlan {
        hoisted,
        enforced: enforced_groups
            .iter()
            .map(|group| HoistedDependency {
                name: group.name.clone(),
                source: describe_source(&group.source, &workspace.root_dir),
                declarations: group.declarations.len(),
                manifests: group
                    .declarations
                    .iter()
                    .map(|declaration| declaration.location.manifest.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            })
            .collect(),
        synced,
        skipped,
        changes,
    })
}

fn load_documents(
    workspace: &Workspace,
    members: &[PathBuf],
) -> Result<BTreeMap<PathBuf, (String, DocumentMut)>, String> {
    let mut documents = BTreeMap::new();
    let mut paths = Vec::with_capacity(members.len() + 1);
    paths.push(workspace.manifest_path.clone());
    paths.extend(members.iter().cloned());

    for path in paths {
        if documents.contains_key(&path) {
            continue;
        }

        let text = if path == workspace.manifest_path {
            workspace.manifest_text.clone()
        } else {
            fs::read_to_string(&path)
                .map_err(|error| format!("failed to read {}: {error}", path.display()))?
        };
        let document = text
            .parse::<DocumentMut>()
            .map_err(|error| format!("failed to parse {}: {error}", path.display()))?;
        documents.insert(path, (text, document));
    }

    Ok(documents)
}
