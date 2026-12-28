use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use toml_edit::{InlineTable, Item, Key, Table, Value};

use crate::text::hoist_disabled_from_comment;
use crate::workspace::normalize_path;

use super::{Conflict, ConflictType};

pub(crate) const SOURCE_KEYS: &[&str] = &[
    "version",
    "path",
    "git",
    "branch",
    "tag",
    "rev",
    "registry",
    "registry-index",
    "package",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Location {
    pub manifest: PathBuf,
    pub target: Option<String>,
    pub section: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    pub location: Location,
    pub package: Option<String>,
    pub default_features: bool,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Version(String),
    Path {
        path: PathBuf,
        version: Option<String>,
    },
    Git {
        source: GitSource,
        version: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitSource {
    pub git: String,
    pub branch: Option<String>,
    pub tag: Option<String>,
    pub rev: Option<String>,
}

/// A normalized dependency definition taken from a nested workspace's
/// `[workspace.dependencies]` table.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceDepDef {
    pub package: Option<String>,
    pub default_features: bool,
    pub source: Source,
    pub features: Vec<String>,
    pub extras: Vec<(String, Value)>,
}

pub(crate) enum ParseResult {
    Declaration(Box<Declaration>),
    Inherited,
    Skip(Conflict),
}

pub(crate) fn parse_declaration(
    manifest: &Path,
    manifest_dir: &Path,
    target: Option<&str>,
    section: &str,
    name: &str,
    item: &Item,
) -> ParseResult {
    if is_workspace_inherited(item) {
        return ParseResult::Inherited;
    }

    if hoist_disabled(item) {
        return ParseResult::Skip(Conflict::new(
            ConflictType::HoistDisabled,
            "disabled by a trailing `hoist = false`, `hoist = no`, or `hoist = skip` comment",
        ));
    }

    if get_str(item, "registry").is_some() || get_str(item, "registry-index").is_some() {
        return ParseResult::Skip(Conflict::new(
            ConflictType::CustomRegistry,
            "custom registry is not supported",
        ));
    }

    let package =
        get_str(item, "package").and_then(|package| (package != name).then(|| package.to_string()));
    let default_features = get_bool(item, "default-features").unwrap_or(true);
    let source = parse_source(manifest_dir, name, item);
    let source = match source {
        Ok(source) => source,
        Err(conflict) => return ParseResult::Skip(conflict),
    };

    ParseResult::Declaration(Box::new(Declaration {
        location: Location {
            manifest: manifest.to_path_buf(),
            target: target.map(str::to_string),
            section: section.to_string(),
            name: name.to_string(),
        },
        package,
        default_features,
        source,
    }))
}

pub(crate) fn parse_workspace_dep_def(
    manifest: &Path,
    workspace_root: &Path,
    name: &str,
    item: &Item,
) -> Result<WorkspaceDepDef, Conflict> {
    if is_workspace_inherited(item) {
        return Err(Conflict::new(
            ConflictType::MissingSource,
            format!(
                "workspace dependency `{name}` in {} cannot itself inherit with `workspace = true`",
                manifest.display()
            ),
        ));
    }

    if get_str(item, "registry").is_some() || get_str(item, "registry-index").is_some() {
        return Err(Conflict::new(
            ConflictType::CustomRegistry,
            "custom registry is not supported",
        ));
    }

    let package =
        get_str(item, "package").and_then(|package| (package != name).then(|| package.to_string()));
    let default_features = get_bool(item, "default-features").unwrap_or(true);
    let source = parse_source(workspace_root, name, item)?;
    let features = parse_features(item, name, manifest)?;
    let mut extras = BTreeMap::new();

    match item {
        Item::Value(Value::InlineTable(table)) => {
            for (key, value) in table.iter() {
                if !is_known_dependency_key(key) {
                    extras.insert(key.to_string(), value.clone());
                }
            }
        }
        Item::Table(table) => {
            for (key, value) in table.iter() {
                if !is_known_dependency_key(key)
                    && let Some(value) = value.as_value()
                {
                    extras.insert(key.to_string(), value.clone());
                }
            }
        }
        _ => {}
    }

    Ok(WorkspaceDepDef {
        package,
        default_features,
        source,
        features,
        extras: extras.into_iter().collect(),
    })
}

fn is_known_dependency_key(key: &str) -> bool {
    SOURCE_KEYS.contains(&key) || matches!(key, "features" | "default-features" | "workspace")
}

fn parse_features(item: &Item, name: &str, manifest: &Path) -> Result<Vec<String>, Conflict> {
    let features = match item {
        Item::Value(Value::InlineTable(table)) => table.get("features"),
        Item::Table(table) => table.get("features").and_then(Item::as_value),
        _ => None,
    };
    let Some(features) = features else {
        return Ok(Vec::new());
    };
    let Some(array) = features.as_array() else {
        return Err(Conflict::new(
            ConflictType::MissingSource,
            format!(
                "dependency `{name}` in {} has a non-array `features` value",
                manifest.display()
            ),
        ));
    };
    let mut result = Vec::with_capacity(array.len());
    for value in array.iter() {
        let Some(feature) = value.as_str() else {
            return Err(Conflict::new(
                ConflictType::MissingSource,
                format!(
                    "dependency `{name}` in {} has a non-string feature",
                    manifest.display()
                ),
            ));
        };
        if !result.iter().any(|existing| existing == feature) {
            result.push(feature.to_string());
        }
    }
    Ok(result)
}

fn parse_source(manifest_dir: &Path, _name: &str, item: &Item) -> Result<Source, Conflict> {
    let version = get_str(item, "version").map(str::to_string);
    let path = get_str(item, "path");
    let git = get_str(item, "git");

    if let Some(path) = path {
        if git.is_some() {
            return Err(Conflict::new(
                ConflictType::AmbiguousSource,
                "both path and git are specified",
            ));
        }
        Ok(Source::Path {
            path: normalize_path(&manifest_dir.join(path)),
            version,
        })
    } else if let Some(git) = git {
        Ok(Source::Git {
            source: GitSource {
                git: git.to_string(),
                branch: get_str(item, "branch").map(str::to_string),
                tag: get_str(item, "tag").map(str::to_string),
                rev: get_str(item, "rev").map(str::to_string),
            },
            version,
        })
    } else if let Some(version) = version {
        Ok(Source::Version(version))
    } else if let Some(version) = item.as_str() {
        Ok(Source::Version(version.to_string()))
    } else {
        Err(Conflict::new(
            ConflictType::MissingSource,
            "no version, path, or git source",
        ))
    }
}

pub(crate) fn visit_dependency_entries<F>(document: &toml_edit::DocumentMut, mut visit: F)
where
    F: FnMut(Option<&str>, &str, &str, &Item),
{
    let root = document.as_table();

    for section in crate::workspace::DEPENDENCY_SECTIONS {
        if let Some(table) = root.get(section).and_then(Item::as_table_like) {
            for (name, item) in table.iter() {
                visit(None, section, name, item);
            }
        }
    }

    if let Some(targets) = root.get("target").and_then(Item::as_table_like) {
        for (target_name, target) in targets.iter() {
            let Some(target) = target.as_table_like() else {
                continue;
            };

            for section in crate::workspace::DEPENDENCY_SECTIONS {
                if let Some(table) = target.get(section).and_then(Item::as_table_like) {
                    for (name, item) in table.iter() {
                        visit(Some(target_name), section, name, item);
                    }
                }
            }
        }
    }
}

pub(crate) fn dependency_item_mut<'a>(
    document: &'a mut Table,
    location: &Location,
) -> Option<&'a mut Item> {
    if let Some(target_name) = &location.target {
        let targets = document.get_mut("target")?.as_table_like_mut()?;
        let target = targets.get_mut(target_name)?.as_table_like_mut()?;
        target
            .get_mut(&location.section)?
            .as_table_like_mut()?
            .get_mut(&location.name)
    } else {
        document
            .get_mut(&location.section)?
            .as_table_like_mut()?
            .get_mut(&location.name)
    }
}

pub(crate) fn is_workspace_inherited(item: &Item) -> bool {
    get_bool(item, "workspace").unwrap_or(false)
}

pub(crate) fn hoist_disabled(item: &Item) -> bool {
    let comment = match item {
        Item::Value(value) => value.decor().suffix().and_then(|suffix| suffix.as_str()),
        Item::Table(table) => table.decor().suffix().and_then(|suffix| suffix.as_str()),
        _ => None,
    };

    comment.is_some_and(hoist_disabled_from_comment)
}

pub(crate) fn get_str<'a>(item: &'a Item, key: &str) -> Option<&'a str> {
    match item {
        Item::Value(Value::InlineTable(table)) => table.get(key).and_then(Value::as_str),
        Item::Table(table) => table.get(key).and_then(Item::as_str),
        _ => None,
    }
}

pub(crate) fn get_bool(item: &Item, key: &str) -> Option<bool> {
    match item {
        Item::Value(Value::InlineTable(table)) => table.get(key).and_then(Value::as_bool),
        Item::Table(table) => table.get(key).and_then(Item::as_bool),
        _ => None,
    }
}

pub(crate) fn rewrite_member_dependency(item: &mut Item) -> Result<(), String> {
    match item {
        Item::Value(Value::String(_)) => {
            let decor = item.as_value().unwrap().decor().clone();
            let mut table = InlineTable::new();
            let _ = table.insert("workspace", Value::from(true));
            let mut value = Value::InlineTable(table);
            *value.decor_mut() = decor;
            *item = Item::Value(value);
            Ok(())
        }
        Item::Value(Value::InlineTable(table)) => {
            rewrite_inline_table(table);
            Ok(())
        }
        Item::Table(table) => {
            for key in SOURCE_KEYS {
                let _ = table.remove(key);
            }
            let _ = table.remove("workspace");
            let _ = table.insert("workspace", Item::Value(Value::from(true)));
            Ok(())
        }
        _ => Err("unsupported dependency declaration".to_string()),
    }
}

fn rewrite_inline_table(table: &mut InlineTable) {
    let decor = table.decor().clone();
    let dotted = table.is_dotted();
    let mut rewritten = InlineTable::new();
    rewritten.set_dotted(dotted);
    let _ = rewritten.insert("workspace", Value::from(true));

    for (key, value) in table.iter() {
        if key != "workspace" && !is_source_key(key) {
            let key = table.key(key).cloned().unwrap_or_else(|| Key::new(key));
            let _ = rewritten.insert_formatted(&key, value.clone());
        }
    }

    *table = rewritten;
    *table.decor_mut() = decor;
}

pub(crate) fn is_source_key(key: &str) -> bool {
    SOURCE_KEYS.contains(&key)
}
