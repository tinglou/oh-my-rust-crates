# Development

This document covers building, testing, and releasing the crates in this workspace.

## Prerequisites

- Rust stable with Edition 2024 support
- Cargo
- Git

## Workspace layout

The Cargo workspace includes:

- `backerror-rs/backerror` and `backerror-rs/backerror-macros`
- `mac-oui/macaddr-ouidb` and `mac-oui/macaddr-ouidb-support`
- `conan2-rs`
- `erfs/erfs-rt` and `erfs/erfs-gen`
- `init-log4rs`
- `cargo-undep`

The `samples` directory is excluded from the workspace.

## Build and test

Run commands from the repository root:

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Some crates depend on native libraries or platform toolchains. If a full workspace build is not available on your machine, target the crate you are changing:

```bash
cargo test -p cargo-undep
cargo test -p cargo-undep --features clap-cli
cargo clippy -p cargo-undep --all-targets -- -D warnings
```

## Releasing

Releases use [cargo-release](https://github.com/crate-ci/crate-release) and [git-cliff](https://git-cliff.org):

- Each crate is released independently with `cargo release <level|version> -p <crate> -x`
- Tags follow the `<crate-name>-v<version>` pattern (e.g. `macaddr-ouidb-v0.3.1`)
- Configure per-crate tag prefixes and changelog paths in a `release.toml` inside each crate directory
- Commits should follow [Conventional Commits](https://www.conventionalcommits.org/); `git-cliff` turns them into per-crate `CHANGELOG.md` entries via a `pre-release-hook`
- Always dry-run first: `cargo release patch -p <crate>` (without `-x`)

## Contributing

Issues and pull requests are welcome. Keep changes focused, run the relevant formatting, test, and lint commands before submitting, and update the matching English and Chinese README files when user-facing behavior changes.
