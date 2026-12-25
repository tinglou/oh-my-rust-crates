//! Read Cargo's `min-publish-age` configuration for the `check` cooldown.
//!
//! Cargo 1.100 stabilizes `registry.global-min-publish-age` (dependency
//! cooldown). When `check` is not given `--min-publish-age`, it reads that key
//! from the same hierarchy Cargo uses: `.cargo/config` and `.cargo/config.toml`
//! from the invocation directory up to the filesystem root, plus
//! `$CARGO_HOME/config.toml` (or `config`). Environment variables and Cargo's
//! crates.io per-registry override are honored as well. If nothing is
//! configured, the default stays 3 days.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::{Document, Item};

use super::outdated::DEFAULT_MIN_PUBLISH_AGE_DAYS;

const GLOBAL_ENV: &str = "CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE";
const CRATES_IO_ENV: &str = "CARGO_REGISTRIES_CRATES_IO_MIN_PUBLISH_AGE";
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

#[derive(Debug, Default)]
struct MinPublishAgeConfig {
    global: Option<i64>,
    crates_io: Option<i64>,
}

/// Resolve the effective minimum publish age in seconds.
///
/// Precedence (highest first): explicit CLI days; environment
/// (`CARGO_REGISTRIES_CRATES_IO_MIN_PUBLISH_AGE` over
/// `CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE`); config files per key, loading
/// `$CARGO_HOME` first and then `.cargo/config.toml`/`.cargo/config` from the
/// filesystem root down to the start directory (closer directories override
/// farther ones, `.toml` over `config`); then the 3-day default. A
/// `registries.crates-io.min-publish-age` value overrides
/// `registry.global-min-publish-age` regardless of its source. A value of `0`
/// disables the cooldown.
pub fn resolve_min_publish_age_secs(workspace_root: &Path, cli_days: Option<u64>) -> i64 {
    let start = config_start_dir(workspace_root);
    let cargo_home = cargo_home_dir();
    let env_global = std::env::var_os(GLOBAL_ENV);
    let env_crates_io = std::env::var_os(CRATES_IO_ENV);
    resolve_with(
        &start,
        cli_days,
        cargo_home.as_deref(),
        env_global.as_deref(),
        env_crates_io.as_deref(),
    )
}

fn resolve_with(
    start_dir: &Path,
    cli_days: Option<u64>,
    cargo_home: Option<&Path>,
    env_global: Option<&OsStr>,
    env_crates_io: Option<&OsStr>,
) -> i64 {
    if let Some(days) = cli_days {
        return days_to_secs(days);
    }

    let mut values = MinPublishAgeConfig::default();
    if let Some(home) = cargo_home {
        load_config_pair(home, &mut values);
    }
    let mut ancestors: Vec<&Path> = start_dir.ancestors().collect();
    for dir in ancestors.drain(..).rev() {
        load_config_pair(&dir.join(".cargo"), &mut values);
    }

    if let Some(secs) = parse_env(env_global) {
        values.global = Some(secs);
    }
    if let Some(secs) = parse_env(env_crates_io) {
        values.crates_io = Some(secs);
    }

    values
        .crates_io
        .or(values.global)
        .unwrap_or_else(|| days_to_secs(DEFAULT_MIN_PUBLISH_AGE_DAYS))
}

fn days_to_secs(days: u64) -> i64 {
    i64::try_from(days.saturating_mul(SECONDS_PER_DAY)).unwrap_or(i64::MAX)
}

fn parse_env(value: Option<&OsStr>) -> Option<i64> {
    value
        .and_then(OsStr::to_str)
        .and_then(parse_min_publish_age)
}

fn config_start_dir(workspace_root: &Path) -> PathBuf {
    let root = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    if let Ok(cwd) = std::env::current_dir() {
        let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
        if cwd.starts_with(&root) {
            return cwd;
        }
    }
    root
}

fn cargo_home_dir() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("CARGO_HOME")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value));
    }
    #[cfg(windows)]
    if let Some(value) = std::env::var_os("USERPROFILE")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value).join(".cargo"));
    }
    if let Some(value) = std::env::var_os("HOME")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value).join(".cargo"));
    }
    None
}

fn load_config_pair(dir: &Path, values: &mut MinPublishAgeConfig) {
    // Legacy `config` is read first; `config.toml` takes precedence when both
    // exist in the same directory.
    load_config_file(&dir.join("config"), values);
    load_config_file(&dir.join("config.toml"), values);
}

fn load_config_file(path: &Path, values: &mut MinPublishAgeConfig) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(document) = text.parse::<Document<String>>() else {
        return;
    };

    if let Some(secs) = document
        .get("registry")
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("global-min-publish-age"))
        .and_then(Item::as_str)
        .and_then(parse_min_publish_age)
    {
        values.global = Some(secs);
    }
    if let Some(secs) = document
        .get("registries")
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("crates-io"))
        .and_then(Item::as_table_like)
        .and_then(|table| table.get("min-publish-age"))
        .and_then(Item::as_str)
        .and_then(parse_min_publish_age)
    {
        values.crates_io = Some(secs);
    }
}

/// Parse Cargo's min-publish-age syntax: `"0"` or `"<N> <unit>"`.
///
/// Units match Cargo's `parse_time_span`: singular or plural seconds, minutes,
/// hours, days, weeks, or months (Cargo's exact month length of 2,629,746s).
fn parse_min_publish_age(text: &str) -> Option<i64> {
    if text == "0" {
        return Some(0);
    }
    let right_i = text.find(|ch: char| !ch.is_ascii_digit())?;
    let (left, mut right) = text.split_at(right_i);
    if let Some(stripped) = right.strip_prefix(' ') {
        right = stripped;
    }
    let count: u64 = left.parse().ok()?;
    let factor: u64 = match right {
        "second" | "seconds" => 1,
        "minute" | "minutes" => 60,
        "hour" | "hours" => 60 * 60,
        "day" | "days" => 24 * 60 * 60,
        "week" | "weeks" => 7 * 24 * 60 * 60,
        "month" | "months" => 2_629_746,
        _ => return None,
    };
    let secs = count.checked_mul(factor)?;
    i64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cargo-undep-config-{}-{count}-{name}",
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

    #[test]
    fn parses_cargo_min_publish_age_syntax() {
        assert_eq!(parse_min_publish_age("0"), Some(0));
        assert_eq!(parse_min_publish_age("0 days"), Some(0));
        assert_eq!(parse_min_publish_age("7 days"), Some(7 * 86_400));
        assert_eq!(parse_min_publish_age("1 day"), Some(86_400));
        assert_eq!(parse_min_publish_age("2 weeks"), Some(14 * 86_400));
        assert_eq!(parse_min_publish_age("1second"), Some(1));
        assert_eq!(parse_min_publish_age("5 minutes"), Some(300));
        assert_eq!(parse_min_publish_age("2 hours"), Some(7_200));
        assert_eq!(parse_min_publish_age("6 months"), Some(6 * 2_629_746));

        for invalid in [
            "",
            "1",
            "second",
            "+2 seconds",
            "-1 days",
            "1.5 days",
            "1 dayz",
            "1 day ",
            " 1 day",
            "7d",
            "seven days",
        ] {
            assert_eq!(parse_min_publish_age(invalid), None, "input: {invalid:?}");
        }
    }

    #[test]
    fn walks_config_hierarchy_and_applies_cli_override() {
        let base = temp_dir("hierarchy");
        let cargo_home = base.join("cargo-home");
        let project = base.join("project");
        let member = project.join("members").join("app");
        fs::create_dir_all(&member).unwrap();

        write(
            &cargo_home.join("config.toml"),
            "[registry]\nglobal-min-publish-age = \"1 days\"\n",
        );
        write(
            &project.join(".cargo/config.toml"),
            "[registry]\nglobal-min-publish-age = \"5 days\"\n",
        );
        write(
            &project.join("members/.cargo/config.toml"),
            "[registry]\nglobal-min-publish-age = \"7 days\"\n",
        );

        // Deeper directory wins over ancestors and CARGO_HOME.
        assert_eq!(
            resolve_with(&member, None, Some(&cargo_home), None, None),
            7 * 86_400
        );
        // From the project root, the project-level config applies.
        assert_eq!(
            resolve_with(&project, None, Some(&cargo_home), None, None),
            5 * 86_400
        );
        // CARGO_HOME config is the lowest-precedence config file.
        let isolated = base.join("isolated");
        fs::create_dir_all(&isolated).unwrap();
        assert_eq!(
            resolve_with(&isolated, None, Some(&cargo_home), None, None),
            86_400
        );
        // Legacy `config` is overridden by `config.toml` in the same dir.
        write(
            &project.join(".cargo/config"),
            "[registry]\nglobal-min-publish-age = \"2 days\"\n",
        );
        assert_eq!(
            resolve_with(&project, None, Some(&cargo_home), None, None),
            5 * 86_400
        );
        // CLI wins over everything.
        assert_eq!(
            resolve_with(&member, Some(9), Some(&cargo_home), None, None),
            9 * 86_400
        );
        // CLI 0 disables the cooldown.
        assert_eq!(
            resolve_with(&member, Some(0), Some(&cargo_home), None, None),
            0
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn env_and_crates_io_override_and_default_fallback() {
        let base = temp_dir("env");
        let project = base.join("project");
        fs::create_dir_all(&project).unwrap();

        // Nothing configured falls back to the 3-day default.
        assert_eq!(
            resolve_with(&project, None, None, None, None),
            DEFAULT_MIN_PUBLISH_AGE_DAYS as i64 * 86_400
        );
        // Environment overrides config-file global.
        write(
            &project.join(".cargo/config.toml"),
            "[registry]\nglobal-min-publish-age = \"5 days\"\n",
        );
        assert_eq!(
            resolve_with(&project, None, None, Some(OsStr::new("2 days")), None),
            2 * 86_400
        );
        // `registries.crates-io.min-publish-age` wins over the global key.
        write(
            &project.join(".cargo/config.toml"),
            "[registry]\nglobal-min-publish-age = \"5 days\"\n\
             [registries.crates-io]\nmin-publish-age = \"10 days\"\n",
        );
        assert_eq!(
            resolve_with(&project, None, None, Some(OsStr::new("2 days")), None),
            10 * 86_400
        );
        // Per-registry env overrides the config file per-registry value.
        assert_eq!(
            resolve_with(
                &project,
                None,
                None,
                Some(OsStr::new("2 days")),
                Some(OsStr::new("4 days"))
            ),
            4 * 86_400
        );
        // Config value `0` disables filtering instead of falling back to 3.
        write(
            &project.join(".cargo/config.toml"),
            "[registry]\nglobal-min-publish-age = \"0\"\n",
        );
        assert_eq!(resolve_with(&project, None, None, None, None), 0);
        // Invalid config values are ignored and fall back safely.
        write(
            &project.join(".cargo/config.toml"),
            "[registry]\nglobal-min-publish-age = \"seven days\"\n",
        );
        assert_eq!(
            resolve_with(&project, None, None, None, None),
            DEFAULT_MIN_PUBLISH_AGE_DAYS as i64 * 86_400
        );
        let _ = fs::remove_dir_all(&base);
    }
}
