use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item};

use crate::workspace::{Workspace, normalize_path};

use super::merge;
use super::parse::{self, Source, WorkspaceDepDef};
use super::render;

#[derive(Debug, Clone)]
struct NestedWorkspace {
    root_dir: PathBuf,
    dependencies: BTreeMap<String, Item>,
}

pub(crate) struct ResolvedNested {
    pub name: String,
    pub def: WorkspaceDepDef,
    pub workspaces: BTreeSet<PathBuf>,
    pub members: BTreeSet<PathBuf>,
    pub declarations: usize,
}

pub(crate) struct MissingNestedSource {
    pub name: String,
    pub member: PathBuf,
}

pub(crate) struct NestedResolution {
    pub resolved: Vec<ResolvedNested>,
    pub missing: Vec<MissingNestedSource>,
}

pub(crate) fn resolve(
    workspace: &Workspace,
    members: &[PathBuf],
    documents: &BTreeMap<PathBuf, (String, DocumentMut)>,
    root_names: &BTreeSet<String>,
) -> Result<NestedResolution, String> {
    let root_document = documents
        .get(&workspace.manifest_path)
        .map(|(_, document)| document)
        .ok_or_else(|| {
            format!(
                "failed to load workspace manifest {}",
                workspace.manifest_path.display()
            )
        })?;
    let parent_dependencies = workspace_dependencies(root_document);

    let mut cache: BTreeMap<PathBuf, Option<NestedWorkspace>> = BTreeMap::new();
    let mut resolved: BTreeMap<String, ResolvedNested> = BTreeMap::new();
    let mut missing = Vec::new();
    let mut missing_seen: BTreeSet<(String, PathBuf)> = BTreeSet::new();

    for manifest in members {
        let chain = nested_workspace_chain(manifest, &workspace.root_dir, &mut cache)?;
        if chain.is_empty() {
            continue;
        }

        let Some((_, document)) = documents.get(manifest) else {
            continue;
        };
        let mut inherited = Vec::new();
        parse::visit_dependency_entries(document, |_, section, name, item| {
            if parse::is_workspace_inherited(item) {
                inherited.push((name.to_string(), section.to_string()));
            }
        });

        for (name, _section) in inherited {
            let mut found: Option<(PathBuf, WorkspaceDepDef)> = None;
            for ws_manifest in &chain {
                let item_and_root = match get_nested_workspace(ws_manifest, &mut cache)? {
                    Some(ws) => ws
                        .dependencies
                        .get(&name)
                        .map(|item| (item.clone(), ws.root_dir.clone())),
                    None => None,
                };
                if let Some((item, ws_root)) = item_and_root {
                    let def = parse::parse_workspace_dep_def(ws_manifest, &ws_root, &name, &item)
                        .map_err(|conflict| {
                        format!(
                            "failed to parse dependency `{name}` in {}: {}",
                            ws_manifest.display(),
                            conflict.reason
                        )
                    })?;
                    found = Some((ws_manifest.clone(), def));
                    break;
                }
            }

            if let Some((origin, def)) = found {
                if root_names.contains(&name) {
                    if let Some(parent_item) = parent_dependencies.get(&name)
                        && let Ok(parent_def) = parse::parse_workspace_dep_def(
                            &workspace.manifest_path,
                            &workspace.root_dir,
                            &name,
                            parent_item,
                        )
                    {
                        check_parent_compatible(
                            &name,
                            &parent_def,
                            &workspace.manifest_path,
                            &def,
                            &origin,
                            manifest,
                            &workspace.root_dir,
                        )?;
                    }
                    continue;
                }

                match resolved.entry(name.clone()) {
                    Entry::Vacant(entry) => {
                        let mut workspaces = BTreeSet::new();
                        workspaces.insert(origin);
                        let mut member_set = BTreeSet::new();
                        member_set.insert(manifest.clone());
                        entry.insert(ResolvedNested {
                            name,
                            def,
                            workspaces,
                            members: member_set,
                            declarations: 1,
                        });
                    }
                    Entry::Occupied(mut entry) => {
                        merge_into_resolved(
                            entry.get_mut(),
                            &def,
                            &origin,
                            manifest,
                            &workspace.root_dir,
                        )?;
                    }
                }
            } else if !root_names.contains(&name)
                && missing_seen.insert((name.clone(), manifest.clone()))
            {
                missing.push(MissingNestedSource {
                    name,
                    member: manifest.clone(),
                });
            }
        }
    }

    Ok(NestedResolution {
        resolved: resolved.into_values().collect(),
        missing,
    })
}

fn nested_workspace_chain(
    member_manifest: &Path,
    parent_root: &Path,
    cache: &mut BTreeMap<PathBuf, Option<NestedWorkspace>>,
) -> Result<Vec<PathBuf>, String> {
    let parent_root = normalize_path(parent_root);
    let member_manifest = normalize_path(member_manifest);
    let Some(mut directory) = member_manifest.parent().map(Path::to_path_buf) else {
        return Ok(Vec::new());
    };

    let mut chain = Vec::new();
    loop {
        let directory_normalized = normalize_path(&directory);
        if directory_normalized == parent_root || !directory_normalized.starts_with(&parent_root) {
            break;
        }

        let candidate = normalize_path(&directory.join("Cargo.toml"));
        if candidate != member_manifest
            && candidate.is_file()
            && get_nested_workspace(&candidate, cache)?.is_some()
        {
            chain.push(candidate);
        }

        if !directory.pop() {
            break;
        }
    }

    Ok(chain)
}

fn get_nested_workspace<'a>(
    manifest_path: &Path,
    cache: &'a mut BTreeMap<PathBuf, Option<NestedWorkspace>>,
) -> Result<Option<&'a NestedWorkspace>, String> {
    if let Entry::Vacant(entry) = cache.entry(manifest_path.to_path_buf()) {
        let text = fs::read_to_string(manifest_path)
            .map_err(|error| format!("failed to read {}: {error}", manifest_path.display()))?;
        let document = text
            .parse::<DocumentMut>()
            .map_err(|error| format!("failed to parse {}: {error}", manifest_path.display()))?;
        let nested = document
            .get("workspace")
            .and_then(Item::as_table_like)
            .map(|_| NestedWorkspace {
                root_dir: manifest_path
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .to_path_buf(),
                dependencies: workspace_dependencies(&document),
            });
        entry.insert(nested);
    }

    Ok(cache.get(manifest_path).and_then(Option::as_ref))
}

fn workspace_dependencies(document: &DocumentMut) -> BTreeMap<String, Item> {
    document
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(Item::as_table_like)
        .map(|table| {
            table
                .iter()
                .map(|(name, item)| (name.to_string(), item.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn merge_into_resolved(
    existing: &mut ResolvedNested,
    incoming: &WorkspaceDepDef,
    origin: &Path,
    member: &Path,
    root_dir: &Path,
) -> Result<(), String> {
    let mut source = existing.def.source.clone();
    if let Err(conflict) = merge::merge_source(&mut source, &incoming.source) {
        return Err(nested_conflict_error(
            &existing.name,
            &existing.workspaces,
            &existing.members,
            &existing.def,
            origin,
            member,
            incoming,
            root_dir,
            &conflict.reason,
        ));
    }

    if existing.def.package != incoming.package {
        return Err(nested_conflict_error(
            &existing.name,
            &existing.workspaces,
            &existing.members,
            &existing.def,
            origin,
            member,
            incoming,
            root_dir,
            "conflicting package names",
        ));
    }

    if existing.def.default_features != incoming.default_features {
        return Err(nested_conflict_error(
            &existing.name,
            &existing.workspaces,
            &existing.members,
            &existing.def,
            origin,
            member,
            incoming,
            root_dir,
            "conflicting default-features values",
        ));
    }

    if !merge::extras_equal(&existing.def.extras, &incoming.extras) {
        return Err(nested_conflict_error(
            &existing.name,
            &existing.workspaces,
            &existing.members,
            &existing.def,
            origin,
            member,
            incoming,
            root_dir,
            "conflicting dependency definitions",
        ));
    }

    existing.def.source = source;
    let mut features: BTreeSet<String> = existing.def.features.iter().cloned().collect();
    features.extend(incoming.features.iter().cloned());
    existing.def.features = features.into_iter().collect();
    existing.workspaces.insert(origin.to_path_buf());
    existing.members.insert(member.to_path_buf());
    existing.declarations += 1;
    Ok(())
}

fn check_parent_compatible(
    name: &str,
    parent_def: &WorkspaceDepDef,
    parent_manifest: &Path,
    child_def: &WorkspaceDepDef,
    child_manifest: &Path,
    member: &Path,
    root_dir: &Path,
) -> Result<(), String> {
    let Some(parent_version) = source_version(&parent_def.source) else {
        return Ok(());
    };
    let Some(child_version) = source_version(&child_def.source) else {
        return Ok(());
    };
    if merge::merge_versions(parent_version, child_version).is_some() {
        return Ok(());
    }

    Err(format!(
        "dependency `{name}` has incompatible version requirements between parent workspace {} ({}) and nested workspace {} ({}): `{parent_version}` and `{child_version}`\nUsed by: {}\nUpdate the upstream manifests so the definitions are compatible, then re-run.",
        parent_manifest.display(),
        def_summary(parent_def, root_dir),
        child_manifest.display(),
        def_summary(child_def, root_dir),
        member.display()
    ))
}

fn source_version(source: &Source) -> Option<&str> {
    match source {
        Source::Version(version) => Some(version),
        Source::Path { version, .. } | Source::Git { version, .. } => version.as_deref(),
    }
}

#[allow(clippy::too_many_arguments)]
fn nested_conflict_error(
    name: &str,
    existing_origins: &BTreeSet<PathBuf>,
    existing_members: &BTreeSet<PathBuf>,
    existing_def: &WorkspaceDepDef,
    incoming_origin: &Path,
    incoming_member: &Path,
    incoming_def: &WorkspaceDepDef,
    root_dir: &Path,
    detail: &str,
) -> String {
    let existing = existing_origins
        .iter()
        .map(|origin| {
            format!(
                "  - {}: {}",
                origin.display(),
                def_summary(existing_def, root_dir)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let members = existing_members
        .iter()
        .map(|member| format!("  - {}", member.display()))
        .chain(std::iter::once(format!(
            "  - {}",
            incoming_member.display()
        )))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "nested workspace dependency `{name}` has conflicting definitions ({detail}):\n{existing}\n  - {}: {}\nUsed by:\n{members}\nFix the upstream nested workspace manifests so they agree, then re-run.",
        incoming_origin.display(),
        def_summary(incoming_def, root_dir)
    )
}

fn def_summary(def: &WorkspaceDepDef, root_dir: &Path) -> String {
    let mut parts = vec![render::describe_source(&def.source, root_dir)];
    if let Some(package) = &def.package {
        parts.push(format!("package = {package:?}"));
    }
    if !def.default_features {
        parts.push("default-features = false".to_string());
    }
    if !def.features.is_empty() {
        parts.push(format!("features = {:?}", def.features));
    }
    parts.join(", ")
}
