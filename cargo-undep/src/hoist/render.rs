use std::path::{Component, Path, PathBuf};

use toml_edit::{Array, InlineTable, Item, Value};

use super::merge::Group;
use super::parse::{Declaration, Source};

pub(crate) fn workspace_item_for(group: &Group, root_dir: &Path) -> Item {
    if group.default_features
        && group.package.is_none()
        && group.workspace_features.is_empty()
        && group.extras.is_empty()
        && let Source::Version(version) = &group.source
    {
        return Item::Value(Value::from(version.clone()));
    }

    let mut table = InlineTable::new();

    if let Some(package) = &group.package {
        let _ = table.insert("package", Value::from(package.clone()));
    }

    match &group.source {
        Source::Version(version) => {
            let _ = table.insert("version", Value::from(version.clone()));
        }
        Source::Path { path, version } => {
            let _ = table.insert("path", Value::from(path_string(path, root_dir)));
            if let Some(version) = version {
                let _ = table.insert("version", Value::from(version.clone()));
            }
        }
        Source::Git { source, version } => {
            let _ = table.insert("git", Value::from(source.git.clone()));
            if let Some(branch) = &source.branch {
                let _ = table.insert("branch", Value::from(branch.clone()));
            }
            if let Some(tag) = &source.tag {
                let _ = table.insert("tag", Value::from(tag.clone()));
            }
            if let Some(rev) = &source.rev {
                let _ = table.insert("rev", Value::from(rev.clone()));
            }
            if let Some(version) = version {
                let _ = table.insert("version", Value::from(version.clone()));
            }
        }
    }

    if !group.workspace_features.is_empty() {
        let mut features = Array::new();
        for feature in &group.workspace_features {
            features.push(feature.clone());
        }
        let _ = table.insert("features", Value::Array(features));
    }

    if !group.default_features {
        let _ = table.insert("default-features", Value::from(false));
    }

    for (key, value) in &group.extras {
        let _ = table.insert(key, value.clone());
    }

    Item::Value(Value::InlineTable(table))
}

pub(crate) fn describe_source(source: &Source, root_dir: &Path) -> String {
    match source {
        Source::Version(version) => format!("version = {version:?}"),
        Source::Path { path, version } => {
            let mut parts = vec![format!("path = {:?}", path_string(path, root_dir))];
            if let Some(version) = version {
                parts.push(format!("version = {version:?}"));
            }
            parts.join(", ")
        }
        Source::Git { source, version } => {
            let mut parts = vec![format!("git = {:?}", source.git)];
            if let Some(branch) = &source.branch {
                parts.push(format!("branch = {branch:?}"));
            }
            if let Some(tag) = &source.tag {
                parts.push(format!("tag = {tag:?}"));
            }
            if let Some(rev) = &source.rev {
                parts.push(format!("rev = {rev:?}"));
            }
            if let Some(version) = version {
                parts.push(format!("version = {version:?}"));
            }
            parts.join(", ")
        }
    }
}

pub(crate) fn declaration_detail(decl: &Declaration, root_dir: &Path) -> String {
    let mut parts = Vec::new();
    parts.push(format!("default-features = {}", decl.default_features));
    match &decl.source {
        Source::Version(v) => parts.push(format!("version = {v:?}")),
        Source::Path { path, version } => {
            parts.push(format!("path = {}", path_string(path, root_dir)));
            if let Some(v) = version {
                parts.push(format!("version = {v:?}"));
            }
        }
        Source::Git { source, version } => {
            parts.push(format!("git = {:?}", source.git));
            if let Some(branch) = &source.branch {
                parts.push(format!("branch = {branch:?}"));
            }
            if let Some(tag) = &source.tag {
                parts.push(format!("tag = {tag:?}"));
            }
            if let Some(rev) = &source.rev {
                parts.push(format!("rev = {rev:?}"));
            }
            if let Some(v) = version {
                parts.push(format!("version = {v:?}"));
            }
        }
    }
    parts.join(", ")
}

pub(crate) fn path_string(path: &Path, root_dir: &Path) -> String {
    let relative = relative_path(path, root_dir);
    if relative.as_os_str().is_empty() {
        ".".to_string()
    } else {
        relative.to_string_lossy().replace('\\', "/")
    }
}

pub(crate) fn relative_path(path: &Path, base: &Path) -> PathBuf {
    let path_components: Vec<Component<'_>> = path.components().collect();
    let base_components: Vec<Component<'_>> = base.components().collect();
    let common = path_components
        .iter()
        .zip(&base_components)
        .take_while(|(left, right)| left == right)
        .count();

    let mut relative = PathBuf::new();
    for _ in common..base_components.len() {
        relative.push("..");
    }
    for component in &path_components[common..] {
        relative.push(component.as_os_str());
    }
    relative
}
