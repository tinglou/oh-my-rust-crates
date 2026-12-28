# Development Guide

This document contains information for contributors and maintainers of `cargo-undep`.

## Building and testing

```bash
# Format check
cargo fmt -p cargo-undep -- --check

# Linting (strict)
cargo clippy -p cargo-undep --all-targets -- -D warnings

# Tests
cargo test -p cargo-undep

# Documentation (no warnings)
RUSTDOCFLAGS='-D warnings' cargo doc -p cargo-undep --no-deps
```

## Project structure

```
cargo-undep/
├── Cargo.toml
├── README.md
├── README-cn.md
├── src/
│   ├── main.rs           # Entry point, command dispatch, no-command table renderer
│   ├── cli.rs            # Clap-based CLI parser (Args, ChangeArgs, CheckArgs, Mode)
│   ├── workspace.rs      # Workspace discovery, member detection, reference checking
│   ├── hoist/            # Dependency hoisting logic
│   │   ├── mod.rs        # HoistPlan, planning orchestration, reporting types
│   │   ├── parse.rs      # Dependency table traversal and declaration parsing
│   │   ├── merge.rs      # Merge rules, version merging, conflict detection
│   │   ├── render.rs     # Workspace item rendering and path formatting
│   │   ├── nested.rs     # Pseudo-nested workspace discovery and dependency sync
│   │   └── tests.rs      # Hoist unit tests
│   ├── manifest.rs       # Duplicate [workspace.dependencies] merging
│   ├── sort.rs           # Category-based dependency sorting
│   ├── cleaner.rs        # Comment-aware line removal
│   ├── git.rs            # Git safety checks
│   └── check/            # Read-only dependency health check
│       ├── mod.rs        # Orchestration, build_report, group-level checks, integration tests
│       ├── model.rs      # Report data types, labels, semantic color tones
│       ├── config.rs     # Cargo min-publish-age config hierarchy and env resolution
│       ├── manifest.rs   # Direct deps and MSRV extraction
│       ├── lockfile.rs   # Cargo.lock parsing, source classification, direct matching
│       ├── registry.rs   # crates.io metadata client with on-disk cache
│       ├── outdated.rs   # Semver update classification, age/staleness, MSRV, notes
│       ├── advisories.rs # Embedded rustsec advisory DB loading/caching and matching
│       ├── license.rs    # SPDX parser, AND/OR evaluation, restricted/weak lists
│       └── report.rs     # Grouped text and comfy-table renderers, color rules
```

## Key design decisions

### CLI
- Four subcommands: `clean` (unused deps), `hoist` (member → workspace), `sort` (dependency table ordering), and `check` (read-only dependency health report)
- Default (no subcommand) reports three categories in order: unused workspace dependencies (clean), direct dependency updates and direct security advisories (check), and hoistable member dependencies (hoist)
- `ChangeArgs` (`--fix`, `--build`, `--allow-dirty`) is carried by `Clean(ChangeArgs)`, `Hoist(ChangeArgs)`, and `Sort(ChangeArgs)` only; `Check(CheckArgs)` does not accept change flags, so rejecting `check --fix`/`--build` falls out of clap parsing
- `Args` keeps global `--verbose`, `--manifest-path`, and `--table`; `--verbose` works for every command (hoist opt-outs, extra check requirements/members)
- `--table` switches the no-command report and `check` to compact `comfy-table` output; destructive commands keep their existing text output
- No-command `--table` renders three tables, each preceded by a title and omitted when empty: (1) Unused — no header, multi-column layout, one dependency name per cell, sorted by name; (2) Direct dependency updates and advisories — `Crate` / `Version` / `Warning` columns; (3) Hoistable — `Dependency` / `Source` / `Declarations` / `Details` columns with `HOISTABLE` (cyan), `ENFORCED` (yellow), `SYNCED` / nested workspace sync (green), `SKIPPED` (gray) rows
- `check --table` uses only `Crate` / `Version` / `Warning` columns; warnings for the same crate/version are aggregated into one row and one `Warning` cell (tone = most severe alert). Text and table modes share the same report set, filtering predicates (`is_quiet_dependency_row`), status labels (`display_status_label`), version labels (`version_with_requirement`), and dependency details (`dependency_info`) so they report the same crates/findings and differ only in layout. Table rows and the warnings inside each `Warning` cell are sorted by category priority (vulnerability/unsound/yanked, restricted license, unmaintained, other license findings, breaking update, requirement update, compatible update, stale, up to date, MSRV, other notices, skipped), with crate name/version tie-breaks for rows and dependency details kept directly after their status warning. Prerelease-only update rows (`prerelease_only.is_some()`) are always quiet and emit no notice. Updates published fewer than `--min-publish-age` ago are filtered out before update analysis and license-change selection, so their version/age fields, breaking notes, and MSRV findings do not appear. `--min-publish-age` takes days; when omitted, `check/config.rs` resolves the cooldown in this order: CLI days; environment (`CARGO_REGISTRIES_CRATES_IO_MIN_PUBLISH_AGE` over `CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE`); config files per key, loading `$CARGO_HOME/config.toml`/`config` first and then `.cargo/config.toml`/`.cargo/config` from the filesystem root down to the invocation directory (or workspace root), so closer directories override farther ones and `.toml` wins over `config` in the same directory; then the 3-day fallback. A `registries.crates-io.min-publish-age` value overrides `registry.global-min-publish-age` regardless of which file or env var supplied it. Cargo's `"0"` and `"N seconds|minutes|hours|days|weeks|months"` syntax is parsed to seconds (sub-day thresholds included); invalid values are ignored and fall through, and `0` disables filtering. When the locked version equals `latest_overall`, the dependency row is omitted in both modes unless the release is stale; findings from other sections still render. Direct dependencies show `locked/requirement` (e.g. `0.1.17/0.1`), collapsing to just `locked` when the requirement exactly equals the locked version (with or without a leading `=`); `requirement: ...` is not repeated. Dependency info omits duplicate `compatible`/`overall` fields when they match, renders stale up-to-date rows as `STALE; latest: N days`, and otherwise prints `locked(N days); latest <version>(M days)` or, when compatible and overall differ, `locked(N days), compatible: <compat>(A days); overall: <overall>(M days)` (with singular `1 day`, no `age`/`is`/`version` filler or internal threshold wording in notes). MSRV notice details use `<required> > <project>` and render as `[MSRV] 1.96.0 > 1.95.0` in the table
- Clap owns command-line parsing

### Check command (`check/`)
- Strictly read-only: never writes `Cargo.toml` or `Cargo.lock`; fatal errors are limited to unreadable workspace manifests, missing/invalid `Cargo.lock`, and CLI parse errors
- Per-dependency problems (network failures, cache misses, advisory DB unavailable, unsupported sources, missing metadata) become `unknown`/`unavailable`/`skipped` entries instead of failing the run, and any findings still exit successfully
- `manifest::collect` gathers direct dependencies across all sections and resolves `[workspace.package]` MSRV inheritance
- Path-source crates are ignored entirely: direct path dependencies produce no update/skipped row, path packages are excluded from license sweeps and from the advisory lockfile passed to rustsec, and their local manifests are not loaded
- `lockfile::load` parses `Cargo.lock`, classifies sources (registry/path/git/custom registry), and matches direct dependency declarations to locked packages by name/requirement/source
- Before any network access, `check/mod.rs::fresh_cache_snapshot` checks whether the advisory database marker and cache files for every registry package in `Cargo.lock` exist and whether the oldest entry is younger than the auto-offline freshness window, which follows `--min-publish-age` (resolved through Cargo config with a 3-day fallback; `--min-publish-age 0` disables automatic offline mode); `--cache-max-age` only controls the RUSTSEC advisory database cache TTL (`0` maps to 24 hours). When fresh and complete, the run automatically uses offline mode, skips crates.io and advisory refreshes, and records `cache_snapshot_age_secs` so the report prints `Mode: offline (fresh cache)` plus `Data: cached N days ago; auto offline (< N days)`; explicit `--offline` stays distinct from auto-offline
- `registry.rs` fetches crates.io metadata with up to 8 workers and caches raw JSON; the cache TTL follows `--min-publish-age` (24 hours when `0`); cache root is `CARGO_UNDEP_CACHE_DIR`, else `XDG_CACHE_HOME/cargo-undep`, else `%LOCALAPPDATA%\cargo-undep\cache` on Windows, else `~/.cache/cargo-undep`, else a temp directory; `--offline` never touches the network. When cached metadata lacks a locked version, `check` calls `refresh_metadata` once per crate to bypass the TTL (unless `--offline` was explicit), updating the cache and using the refreshed data for the rest of the report. A configured mirror API is probed by only the first request (concurrent workers wait on shared state); if that probe fails or 404s, the rest of the run uses crates.io directly
- `outdated.rs` uses the locked version as the semver compatibility baseline: latest compatible = highest stable non-yanked semver-compatible version; latest overall = highest non-yanked version (including prereleases but excluding yanked); status is `CompatibleUpdate` if the declared requirements already allow it, `RequirementUpdate` if not, and `BreakingUpdate` if only incompatible versions exist; prereleases are not selected as stable targets and prerelease-only updates are ignored by the report; yanked current versions are flagged separately
- Age/staleness uses publication timestamps relative to `Utc::now()` (injectable for tests); `--stale-days` defaults to 365 and the comparison is strict (`age > stale_days`); `--min-publish-age` resolves through Cargo config with a 3-day fallback and ignores newer releases younger than `min_publish_age_secs` (strictly younger than the cooldown); both the locked version and the newest release are evaluated, surfacing through the `STALE` status and concise age details rather than threshold-worded notes
- MSRV compares dependency `rust-version` values against the project MSRV (`[workspace.package].rust-version` / root package) falling back to the current toolchain version, reporting concise `<required> > <project>` notice details
- `advisories.rs` embeds the `rustsec` crate to load the advisory database, caches `advisory-db` with a TTL derived from `--cache-max-age`, refreshes when online and stale, and matches advisories across the full `Cargo.lock` graph; failures degrade to an unavailable database plus a skipped item. `cached_database_age_secs` exposes the marker age for the cache snapshot check
- `license.rs` implements a small SPDX parser/evaluator: hardcoded restricted strong/network copyleft and non-commercial lists, weak-copyleft watch list, `AND` takes the worst operand, `OR` succeeds when any alternative is acceptable, legacy `/` is treated as `OR`; missing license, invalid SPDX, and license-file-only packages are reported as manual-review findings; license changes between locked and latest stable are reported only when the new license does not allow closed-source commercial use (`LicenseRisk::Allowed` changes are suppressed)
- Security, yanked-version, and license sweeps always cover the entire non-path lockfile graph; `--all` only adds transitive dependency update rows. `report.rs::security_warning_body` is shared by text and table output; unmaintained advisories drop the redundant title (which typically repeats the crate name and `is unmaintained`) and render as `[UNMAINTAINED] <id>: direct` / `transitive`, yanked findings omit the redundant `locked version is yanked` prefix, while vulnerability/unsound/notice titles and patched ranges are kept. `LicenseFinding::direct` records whether the workspace declares the crate, and `report.rs::license_warning_body` appends `; direct` / `; transitive` in both formats; simple license findings drop detail that merely restates the label/license, composite expressions keep the offending operand, invalid SPDX keeps only the parse error, and license changes render as `old -> new` instead of a duplicate sentence. `check` context lines and skip/progress wording use the concise `Manifest` / `Mode` / `Advisories` / `Checked ...; no files modified` forms, with concise skipped details (for example `not cached (offline)`, `not found on crates.io`, `not in registry metadata`)
- `check/mod.rs` builds the `CheckReport`; `run` enables `CheckOptions::progress` so concise waiting hints (`Fetching crates.io metadata for N crates...`, `Fetching RUSTSEC advisories...`) are written to stderr before online crates.io metadata requests and before an advisory database download, while direct `build_report` calls (tests) stay silent by default. Integration tests use a fully offline fixture cache to cover updates, yanked versions, MSRV notices, advisories, licenses, license changes, source skips, degraded data, and read-only behavior

### Report rendering and color (`check/report.rs`)
- Text and table renderers share `Tone` -> ANSI/color mappings; color is enabled only when stdout is a TTY and `NO_COLOR` is unset/empty; status labels are always present so color is never the only signal
- Shared table style (`style_table`): `comfy-table` with only a header separator (`─`), `ContentArrangement::Disabled`, single-space padding, no vertical bars or outer frame
- RUSTSEC advisory IDs render as Markdown links in text output (`rustsec_advisory_link`) and are wrapped in clickable OSC 8 hyperlinks after table layout in colored table output (`hyperlink_rustsec_ids`) so escape sequences never affect column width calculations
- When color is enabled, `crossterm::style::force_color_output(true)` is called so comfy-table/crossterm emit colors even if an unrelated host `NO_COLOR` is set; when disabled, `force_no_tty()` is used; tests assert colored output strips to the exact uncolored output
- Color rules: red bold for vulnerability/unsound/restricted license/current yanked; red for license changes into restricted licenses; yellow for unmaintained/weak copyleft/stale/breaking/MSRV/manual-review license findings; cyan for compatible updates; green for up to date; gray for skipped/unsupported/unknown/unavailable
- Text output is grouped (`Security`, `License findings`, `License changes`, `Direct dependencies`, optional `Transitive dependencies`, `Notices`, `Skipped / unavailable`) and shows the same filtered dependency rows and shared detail strings as the table; transitive findings (transitive security/license findings, license changes for crates not declared directly, non-quiet transitive update rows, or transitive MSRV notices) each get an indented new line under the finding suggesting `Run \`cargo tree --target all -i <crate>\` to find the reverse dependency chain.` with the finding's crate name (table output never prints these hints); within the text report, `License findings` and `License changes` are ordered by risk priority (restricted, weak copyleft, missing, unrecognized/invalid, license-file/allowed) and then crate name/version, while dependency sections stay ordered by crate name/version; table output aggregates all findings per crate/version into one row with `Crate` / `Version` / `Warning` columns (warning text separates alerts with `; ` in category order, rows are sorted by their highest-priority warning category and then crate name/version, and the cell takes the most severe tone: red bold > red > yellow > cyan > green > gray); stale up-to-date rows use the shared `STALE` status label in both formats; fresh locked==latest rows are skipped and an `OK: no findings` row is emitted when no table rows remain

### Workspace discovery
- Reads `[workspace]` from root `Cargo.toml`
- Supports `members` (globs), `exclude`, and auto-discovery of path dependencies
- Explicit literal members are not filtered by `exclude` (matching Cargo), while glob expansions and auto-discovered path members are filtered; this allows explicit members under `exclude = ["deps"]` in pseudo-nested submodule/subtree workspaces
- Root package (if present) is also a member
- `find_workspace_manifest` falls back to line-based `[workspace]` detection when the manifest is invalid TOML
- `Workspace::load` is strict; `Workspace::load_for_sort` merges duplicate root `[workspace.dependencies]` entries before parsing and keeps both the original and merged text
- Member manifests are always parsed strictly, so duplicate keys outside the root workspace dependencies still fail

### Reference detection
A dependency is "used" if any member declares `workspace = true` in any dependency table (normal, dev, build, target-specific). Both inline and sub-table forms supported.

### Comment handling (cleaner.rs)
- Removes comments directly above a deleted dependency if contiguous (no blank line)
- Preserves commented-out dependency lines (`# name = value`) as boundaries
- Preserves CRLF line endings

### Hoisting logic (`hoist/`)
- Collects all member dependency declarations
- Groups by dependency key
- Merges compatible version requirements (caret semantics, max lower bound)
- Skips on: version conflict, default-features mismatch, path/git mismatch, package alias mismatch, custom registry
- Preserves member-level `features`, `optional`, `default-features`
- `--hoist --fix` also enforces inheritance for deps already in `[workspace.dependencies]`
- Pseudo-nested workspaces: for `workspace = true` declarations in members under a nested `[workspace]` manifest (walking upward until the parent root), `nested.rs` searches nested `[workspace.dependencies]` from nearest to farthest, copies the complete definition into the parent root manifest, and relocates `path` relative to the parent root with forward slashes; the nested manifests are never modified
- Multiple nested definitions merge under the normal hoist rules (compatible versions, ordered feature union, matching `default-features`, package, and extra attributes); unmergeable nested conflicts are fatal and abort the plan before any file is written, with dependency name, conflicting values, workspace manifest paths, and using members in the error
- A parent definition is preserved when its semantic version requirement is compatible with the nested source (including different source types); incompatible parent/nested semantic version requirements are fatal
- Inherited declarations with no source in the parent or nested workspaces are reported as skipped with `MissingWorkspaceSource`
- Synced dependencies are reported separately in `HoistPlan::synced`, text output, and green table rows; scoped runs still write them to the parent root manifest, and repeated runs are idempotent with comments/formatting/CRLF preserved

### Duplicate merging (manifest.rs)
- Duplicate keys are invalid TOML, so `toml_edit` cannot parse a manifest that contains them
- `toml_parser` lexes the text and its event stream provides spans for the keys and values inside the exact `[workspace.dependencies]` table
- Each individual value is parsed with `toml_edit` and merged; the surrounding document text is rebuilt from spans
- `features` are combined as an ordered union; versions use `hoist::merge_versions`; source fields must match exactly
- Conflicting versions or sources return an error before any replacement is applied, so no partial file is written
- Prefix comments are deduplicated above the merged entry; one trailing comment stays inline, preferring a `# category = ...` comment so sorting still classifies correctly
- Only the root `[workspace.dependencies]` table is scanned; table-form `[workspace.dependencies.foo]` duplicates produce a clear error
- CRLF line endings are preserved and the merge is idempotent

### Sorting logic (sort.rs)
- Targets `[workspace.dependencies]` and each member's `[dependencies]` only
- Root duplicate workspace dependencies are merged before sorting, regardless of table size
- The root manifest is compared against `original_manifest_text`, so a deduplication-only change is still reported
- `cargo metadata` is skipped while the on-disk manifest still has duplicate keys; `sort --fix` writes the merged manifest, reloads it, and re-plans so categories can be applied in a second pass
- Tables with fewer than 10 entries are left untouched
- A category written in a dependency's trailing comment (`# category = ...`) overrides every other rule
- Path dependencies form the first `path` group
- Other dependencies are grouped by the first crate category from `cargo metadata`
- Categories are normalized to the segment before `::` (for example, `development-tools::profiling` becomes `development-tools`)
- Missing categories go into the final `misc` group
- Entries within a group are sorted by dependency key
- Each group starts with a `# --- category ---` comment
- `toml_edit` moves each entry together with contiguous comments above it and any inline comment after it
- The operation is idempotent; previously generated group comments are replaced

### Version merging
Simple caret versions only (e.g., `1.0`, `1.2.5`, `^1.2`). Merges by taking the maximum lower bound within same major (or same minor for 0.x). Non-simple versions (exact, tilde, ranges) require exact match.

### Git safety
`clean --fix` and `hoist --fix` require a clean git work tree (git available, inside repo, `git status --porcelain` empty). `sort --fix` only refuses when a `Cargo.toml` has uncommitted changes. `--allow-dirty` bypasses these checks.

### Check command configuration and non-goals
- Environment overrides: `CARGO_UNDEP_CACHE_DIR` sets the cache root for crates.io metadata and the advisory database (also used by tests to keep fixtures offline and isolated)
- `CheckOptions` allows injecting `cache_dir`, `now`, and `use_color` for deterministic tests; production uses `Utc::now`, the default cache dir, and TTY/`NO_COLOR` detection
- The MVP intentionally excludes JSON output, automatic upgrades, custom registry authentication, and git remote inspection
- The license list and policy are intentionally small, explicit, and hardcoded in `license.rs`

## Adding a new test

Tests are in the same file as the module (inline `#[cfg(test)]` modules). Use the existing fixtures in `workspace.rs` as patterns.

## Releasing

```bash
# Update version in Cargo.toml
cargo publish --dry-run
cargo publish
```

## License

Apache-2.0