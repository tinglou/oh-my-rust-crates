use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use toml_edit::Value;

use super::parse::{Declaration, Source, WorkspaceDepDef};
use super::{Conflict, ConflictType};

#[derive(Debug, Clone)]
pub(crate) struct Group {
    pub name: String,
    pub package: Option<String>,
    pub default_features: bool,
    pub default_features_conflict: bool,
    pub source: Source,
    pub declarations: Vec<Declaration>,
    pub workspace_features: BTreeSet<String>,
    pub extras: Vec<(String, Value)>,
    pub nested_members: BTreeSet<PathBuf>,
    pub nested_origins: BTreeSet<PathBuf>,
    pub nested_declarations: usize,
}

impl Group {
    pub(crate) fn new(name: String, declaration: Declaration) -> Self {
        Self {
            name,
            package: declaration.package.clone(),
            default_features: declaration.default_features,
            default_features_conflict: false,
            source: declaration.source.clone(),
            declarations: vec![declaration],
            workspace_features: BTreeSet::new(),
            extras: Vec::new(),
            nested_members: BTreeSet::new(),
            nested_origins: BTreeSet::new(),
            nested_declarations: 0,
        }
    }

    pub(crate) fn from_nested(name: String, def: &WorkspaceDepDef) -> Self {
        Self {
            name,
            package: def.package.clone(),
            default_features: def.default_features,
            default_features_conflict: false,
            source: def.source.clone(),
            declarations: Vec::new(),
            workspace_features: def.features.iter().cloned().collect(),
            extras: def.extras.clone(),
            nested_members: BTreeSet::new(),
            nested_origins: BTreeSet::new(),
            nested_declarations: 0,
        }
    }

    pub(crate) fn merge(&mut self, declaration: &Declaration) -> Result<(), Conflict> {
        if self.package != declaration.package {
            return Err(Conflict::new(
                ConflictType::PackageConflict,
                "conflicting package names",
            ));
        }

        merge_source(&mut self.source, &declaration.source)?;

        if self.default_features != declaration.default_features {
            self.default_features_conflict = true;
        }

        self.declarations.push(declaration.clone());
        Ok(())
    }

    pub(crate) fn merge_workspace_def(&mut self, def: &WorkspaceDepDef) -> Result<(), Conflict> {
        if self.package != def.package {
            return Err(Conflict::new(
                ConflictType::PackageConflict,
                "conflicting package names",
            ));
        }

        merge_source(&mut self.source, &def.source)?;

        if self.default_features != def.default_features {
            self.default_features_conflict = true;
        }

        self.workspace_features.extend(def.features.iter().cloned());
        if !extras_equal(&self.extras, &def.extras) {
            return Err(Conflict::new(
                ConflictType::DefinitionConflict,
                "conflicting dependency definitions",
            ));
        }

        Ok(())
    }

    pub(crate) fn attach_nested(
        &mut self,
        members: &BTreeSet<PathBuf>,
        origins: &BTreeSet<PathBuf>,
        declarations: usize,
    ) {
        self.nested_members.extend(members.iter().cloned());
        self.nested_origins.extend(origins.iter().cloned());
        self.nested_declarations += declarations;
    }
}

pub(crate) fn extras_equal(left: &[(String, Value)], right: &[(String, Value)]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|((left_key, left_value), (right_key, right_value))| {
                left_key == right_key && left_value.to_string() == right_value.to_string()
            })
}

pub(crate) fn merge_source(current: &mut Source, incoming: &Source) -> Result<(), Conflict> {
    match (current, incoming) {
        (Source::Version(current), Source::Version(incoming)) => {
            let merged = merge_versions(current, incoming).ok_or_else(|| {
                Conflict::new(
                    ConflictType::VersionConflict,
                    format!("incompatible version requirements `{current}` and `{incoming}`"),
                )
            })?;
            *current = merged;
            Ok(())
        }
        (
            Source::Path { path, version },
            Source::Path {
                path: incoming_path,
                version: incoming_version,
            },
        ) => {
            if path.as_path() != incoming_path.as_path() {
                return Err(Conflict::new(ConflictType::PathConflict, "different paths"));
            }
            merge_optional_versions(version, incoming_version)
        }
        (
            Source::Git { source, version },
            Source::Git {
                source: incoming_source,
                version: incoming_version,
            },
        ) => {
            if source != incoming_source {
                return Err(Conflict::new(
                    ConflictType::GitConflict,
                    "different git sources",
                ));
            }
            merge_optional_versions(version, incoming_version)
        }
        _ => Err(Conflict::new(
            ConflictType::SourceTypeConflict,
            "conflicting source types",
        )),
    }
}

pub(crate) fn merge_optional_versions(
    current: &mut Option<String>,
    incoming: &Option<String>,
) -> Result<(), Conflict> {
    match (current.clone(), incoming.clone()) {
        (None, None) => Ok(()),
        (Some(left), Some(right)) => {
            let merged = merge_versions(&left, &right).ok_or_else(|| {
                Conflict::new(
                    ConflictType::VersionConflict,
                    format!("incompatible version requirements `{left}` and `{right}`"),
                )
            })?;
            *current = Some(merged);
            Ok(())
        }
        _ => Err(Conflict::new(
            ConflictType::PartialVersion,
            "version is specified only by some declarations",
        )),
    }
}

pub(crate) fn merge_versions(left: &str, right: &str) -> Option<String> {
    if left == right {
        return Some(left.to_string());
    }
    if left == "*" {
        return Some(right.to_string());
    }
    if right == "*" {
        return Some(left.to_string());
    }

    let left = SimpleVersion::parse(left)?;
    let right = SimpleVersion::parse(right)?;

    if left.major != right.major {
        return None;
    }

    if left.major == 0 {
        match (left.minor, right.minor) {
            (Some(left_minor), Some(right_minor)) if left_minor == right_minor => {
                if left_minor == 0 && left.patch != right.patch {
                    return None;
                }
            }
            (None, None) => {
                if left.patch != right.patch {
                    return None;
                }
            }
            _ => return None,
        }
    }

    Some(left.max(right).to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SimpleVersion {
    major: u64,
    minor: Option<u64>,
    patch: Option<u64>,
}

impl SimpleVersion {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('^').unwrap_or(text);
        if text.is_empty() {
            return None;
        }

        let mut parts = text.split('.');
        let major = parse_version_part(parts.next()?)?;
        let minor = match parts.next() {
            Some(part) => Some(parse_version_part(part)?),
            None => None,
        };
        let patch = match parts.next() {
            Some(part) => Some(parse_version_part(part)?),
            None => None,
        };

        if parts.next().is_some() {
            return None;
        }

        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

impl fmt::Display for SimpleVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.major)?;
        if let Some(minor) = self.minor {
            write!(formatter, ".{minor}")?;
            if let Some(patch) = self.patch {
                write!(formatter, ".{patch}")?;
            }
        }
        Ok(())
    }
}

fn parse_version_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}
