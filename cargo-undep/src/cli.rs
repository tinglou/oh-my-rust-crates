//! Command-line argument parsing with clap.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args as ClapArgs, Parser, Subcommand};

/// Options for the read-only `check` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ClapArgs)]
pub struct CheckArgs {
    /// Use only cached crates.io metadata and advisory database (no network)
    #[arg(long)]
    pub offline: bool,
    /// Include transitive dependencies in the update report
    #[arg(long)]
    pub all: bool,
    /// Report releases older than this many days as stale
    #[arg(long, value_name = "DAYS", default_value_t = 365)]
    pub stale_days: u64,
    /// Ignore updates published fewer than this many days ago (0 disables; when omitted, reads Cargo's registry.global-min-publish-age and falls back to 3)
    #[arg(long, value_name = "DAYS")]
    pub min_publish_age: Option<u64>,
    /// Use a complete local cache without network when it was updated fewer than this many days ago (0 disables auto-offline)
    #[arg(long, value_name = "DAYS", default_value_t = 7)]
    pub cache_max_age: u64,
}

/// Options shared by commands that can change manifests: `clean`, `hoist`, and `sort`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ClapArgs)]
pub struct ChangeArgs {
    /// Apply changes for the selected command
    #[arg(long)]
    pub fix: bool,
    /// After --fix with changes, run `cargo build --all-targets` to verify
    #[arg(long)]
    pub build: bool,
    /// Allow --fix with uncommitted git changes or no git
    #[arg(long)]
    pub allow_dirty: bool,
}

/// Selected operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum Mode {
    /// Report or remove unused workspace dependencies
    Clean(ChangeArgs),
    /// Report or move compatible member dependency sources
    Hoist(ChangeArgs),
    /// Report or sort dependency tables, merging duplicate workspace dependencies
    Sort(ChangeArgs),
    /// Read-only report of updates, staleness, MSRV, RUSTSEC advisories, and licenses
    Check(CheckArgs),
}

/// Parsed command-line options.
#[derive(Debug, Default, Parser)]
#[command(
    name = "cargo-undep",
    bin_name = "cargo undep",
    version,
    about = "Find unused workspace dependencies, hoist member dependencies, sort dependency tables, or check dependency health",
    after_help = "Without COMMAND, the tool reports unused and hoistable dependencies. --table renders the no-command and `check` reports as compact colored tables. --fix/--build/--allow-dirty are accepted by `clean`, `hoist`, and `sort`. `check` is read-only and rejects --fix/--build. When run from a member directory, `hoist` only processes crates under the current directory."
)]
pub struct Args {
    /// Command to run
    #[command(subcommand)]
    pub mode: Option<Mode>,
    /// Show detailed skip reasons, including hoist opt-out comments, and extra check details
    #[arg(long, global = true)]
    pub verbose: bool,
    /// Path to the workspace root Cargo.toml
    #[arg(long, global = true, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,
    /// Render compact colored tables instead of grouped text (no command and `check`)
    #[arg(long, global = true)]
    pub table: bool,
}

impl Args {
    /// Parse the process arguments.
    ///
    /// `--help` and `--version` print their output and terminate the process.
    ///
    /// When invoked as `cargo undep`, Cargo passes the subcommand name as the
    /// first argument (`argv[1] == "undep"`), so it is stripped here.
    pub fn parse() -> Result<Self, String> {
        let mut argv: Vec<OsString> = std::env::args_os().collect();
        if argv
            .get(1)
            .is_some_and(|arg| arg.to_string_lossy() == "undep")
        {
            argv.remove(1);
        }

        Self::parse_from(argv)
    }

    fn parse_from<I, T>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        match Self::try_parse_from(args) {
            Ok(args) => Ok(args),
            Err(error) if error.use_stderr() => Err(error.to_string()),
            Err(error) => {
                print!("{error}");
                std::process::exit(0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(items: &[&str]) -> Result<Args, String> {
        let mut args = vec!["cargo-undep"];
        args.extend_from_slice(items);
        Args::parse_from(args)
    }

    fn change(fix: bool, build: bool, allow_dirty: bool) -> ChangeArgs {
        ChangeArgs {
            fix,
            build,
            allow_dirty,
        }
    }

    #[test]
    fn parses_clean_changes() {
        let args = parse(&["clean", "--fix", "--allow-dirty"]).unwrap();
        assert_eq!(args.mode, Some(Mode::Clean(change(true, false, true))));
        assert!(args.manifest_path.is_none());
        assert!(!args.verbose);
    }

    #[test]
    fn parses_no_command() {
        let args = parse(&[]).unwrap();
        assert_eq!(args.mode, None);
        assert!(!args.verbose);
    }

    #[test]
    fn parses_hoist() {
        let args = parse(&["hoist", "--fix"]).unwrap();
        assert_eq!(args.mode, Some(Mode::Hoist(change(true, false, false))));
    }

    #[test]
    fn parses_sort() {
        let args = parse(&["sort", "--fix", "--build"]).unwrap();
        assert_eq!(args.mode, Some(Mode::Sort(change(true, true, false))));
    }

    #[test]
    fn parses_check_with_defaults() {
        let args = parse(&["check"]).unwrap();
        assert_eq!(
            args.mode,
            Some(Mode::Check(CheckArgs {
                offline: false,
                all: false,
                stale_days: 365,
                min_publish_age: None,
                cache_max_age: 7,
            }))
        );
        assert!(!args.table);
    }

    #[test]
    fn parses_check_options() {
        let args = parse(&[
            "check",
            "--table",
            "--offline",
            "--all",
            "--stale-days",
            "90",
            "--min-publish-age",
            "5",
            "--cache-max-age",
            "14",
            "--verbose",
        ])
        .unwrap();
        assert_eq!(
            args.mode,
            Some(Mode::Check(CheckArgs {
                offline: true,
                all: true,
                stale_days: 90,
                min_publish_age: Some(5),
                cache_max_age: 14,
            }))
        );
        assert!(args.verbose);
        assert!(args.table);
    }

    #[test]
    fn parses_no_command_with_table() {
        let args = parse(&["--table"]).unwrap();
        assert_eq!(args.mode, None);
        assert!(args.table);
    }

    #[test]
    fn rejects_fix_and_build_with_check() {
        assert!(parse(&["check", "--fix"]).is_err());
        assert!(parse(&["check", "--build"]).is_err());
        assert!(parse(&["check", "--fix", "--build"]).is_err());
        assert!(parse(&["check", "--allow-dirty"]).is_err());
        assert!(parse(&["--fix", "check"]).is_err());
    }

    #[test]
    fn rejects_invalid_stale_days() {
        assert!(parse(&["check", "--stale-days", "abc"]).is_err());
        assert!(parse(&["check", "--min-publish-age", "abc"]).is_err());
    }

    #[test]
    fn rejects_fix_without_command() {
        assert!(parse(&["--fix"]).is_err());
        assert!(parse(&["--build"]).is_err());
        assert!(parse(&["--allow-dirty"]).is_err());
    }

    #[test]
    fn parses_global_verbose() {
        let args = parse(&["hoist", "--verbose"]).unwrap();
        assert_eq!(args.mode, Some(Mode::Hoist(ChangeArgs::default())));
        assert!(args.verbose);

        let args = parse(&["--verbose", "check"]).unwrap();
        assert_eq!(
            args.mode,
            Some(Mode::Check(CheckArgs {
                offline: false,
                all: false,
                stale_days: 365,
                min_publish_age: None,
                cache_max_age: 7,
            }))
        );
        assert!(args.verbose);

        let args = parse(&["--verbose"]).unwrap();
        assert_eq!(args.mode, None);
        assert!(args.verbose);
    }

    #[test]
    fn parses_manifest_path() {
        let args = parse(&["clean", "--manifest-path", "some/Cargo.toml"]).unwrap();
        assert_eq!(args.manifest_path, Some(PathBuf::from("some/Cargo.toml")));

        let args = parse(&["--manifest-path=other/Cargo.toml", "hoist"]).unwrap();
        assert_eq!(args.manifest_path, Some(PathBuf::from("other/Cargo.toml")));
    }

    #[test]
    fn rejects_unknown_argument() {
        assert!(parse(&["--nope"]).is_err());
    }

    #[test]
    fn rejects_multiple_commands() {
        assert!(parse(&["clean", "hoist"]).is_err());
    }
}
