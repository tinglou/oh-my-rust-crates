# cargo-undep

[中文说明](README-cn.md)

Find and remove unused `[workspace.dependencies]` from a Cargo workspace, hoist compatible member dependency sources into `[workspace.dependencies]`, merge and sort dependency tables, and run a read-only dependency health check (updates, staleness, MSRV, RUSTSEC advisories, and licenses).

## Key capabilities

### `clean` — Find and remove unused workspace dependencies

Scans every workspace member for `workspace = true` inheritance. A workspace dependency that no member inherits is reported as unused. With `--fix`, it is removed from the root `Cargo.toml` together with its directly attached comments.

### `hoist` — Hoist member dependency sources into workspace dependencies

Finds dependencies that can safely be declared once in `[workspace.dependencies]` and inherited by their member crates. Moves only the source (`version`, `path`, `git`) to the workspace level; member-level attributes (`features`, `optional`, `default-features`) stay in the member crate. With `--fix`, also enforces inheritance for dependencies already declared in `[workspace.dependencies]`.

Pseudo-nested workspaces are supported automatically. When a parent workspace explicitly lists crates from a nested workspace (for example a submodule/subtree under `deps/`, commonly with `exclude = ["deps"]`) and those crates inherit `workspace = true` dependencies whose source exists only in the nested workspace's `[workspace.dependencies]`, `hoist` copies the missing definitions into the parent root `[workspace.dependencies]`. Definitions are searched from the nearest nested workspace outward, copied in full (version, path, git, package, features, default-features, and extra attributes), and path values are rewritten relative to the parent workspace root using forward slashes. Compatible definitions from multiple nested workspaces are merged; incompatible definitions abort the run before any file is written. When the parent already declares the dependency, the parent definition is kept; only incompatible semantic version requirements abort the run. A `workspace = true` declaration with no source in the parent or any nested workspace is reported as skipped (`missing workspace source`). Synced entries are reported in a separate `Nested workspace dependencies to sync (N):` section (and as green `nested workspace sync` rows in table mode); only the parent root manifest is modified, never the nested workspace manifests.

Add a trailing comment `# hoist = false`, `# hoist = no`, or `# hoist = skip` to a member dependency to opt it out. The dependency is then left untouched in every member and reported as skipped. Annotations can be combined with `category`, separated by commas or semicolons, in any order, for example `# hoist = false, category = parsing`. Dependencies skipped only because of this opt-out are hidden by default; use `--verbose` to list them. Dependencies skipped for any other reason are always shown.

### `sort` — Merge duplicates and group dependency tables by path and category

Merges duplicate entries in the root `[workspace.dependencies]` table into a single entry. Duplicate keys are invalid TOML, so this repair happens before sorting and does not depend on the table size. `features` are combined as an ordered union, compatible version requirements are merged (for example `1` and `1.2` become `1.2`), and source fields such as `path`, `git`, and `package` must match. Conflicting versions or sources abort the whole run without writing any file. Comments above and after each duplicate are preserved; a `# category = ...` comment stays on the merged entry so it still controls classification.

After merging, sorts `[workspace.dependencies]` and every member's `[dependencies]` table when they contain at least 10 entries. Smaller member tables and target-specific tables such as `[target.'cfg(unix)'.dependencies]` are not sorted themselves, but a trailing `# category = ...` annotation on their dependencies is still used to classify the matching entry when sorting `[workspace.dependencies]`, and that annotation is copied onto the workspace entry (an existing workspace annotation is kept). Path dependencies come first, other dependencies are grouped by their crate's first category, and dependencies without a category go into a final `misc` group. A trailing comment such as `# category = network-programming` overrides all other classification. Groups are separated by comment lines and entries are sorted by name. Contiguous comments above a dependency and any trailing comment on its line move with the entry. Member `[dependencies]` tables and the root package's `[dependencies]` table are sorted but never deduplicated.

### `check` — Read-only dependency health report

Reports outdated direct dependencies, release ages and staleness, MSRV compatibility, RUSTSEC advisories across the `Cargo.lock` graph, license findings and license changes, plus MVP notices such as yanked locked versions, unsupported sources (git, custom registry), and missing metadata. Path-source crates are ignored entirely (they are workspace/local packages rather than registry dependencies). `check` never writes `Cargo.toml` or `Cargo.lock`; it exits non-zero only for fatal errors such as an unreadable workspace, a missing or invalid `Cargo.lock`, or invalid arguments. Findings such as advisories, restricted licenses, stale releases, or unavailable data are reported and still exit successfully.

By default only direct dependencies get update rows; pass `--all` to include transitive dependency updates. Advisories, yanked versions, and license checks always cover every non-path package in `Cargo.lock`. Metadata is fetched from crates.io and cached in a local cache directory (override with `CARGO_UNDEP_CACHE_DIR`). Before fetching, `check` inspects the local cache: when the advisory database and metadata for every registry package in `Cargo.lock` are present and the oldest cached entry is younger than the auto-offline freshness window, which follows `--min-publish-age` (resolved through Cargo config, with a 3-day fallback; `--min-publish-age 0` disables automatic offline mode), it automatically switches to offline mode, skips all network requests, and prints `Data: cached N days ago; auto offline (< N days)` (or `less than 1 day ago`). If a locked version is missing from the cached metadata, `check` re-fetches that crate's metadata once, ignoring the cache TTL (explicit `--offline` still disables network access). Use `--offline` to force offline mode even if the cache is missing or stale and report missing data as skipped/unavailable; `--cache-max-age` only controls the RUSTSEC advisory database cache TTL (`0` maps to 24 hours). When online fetching is needed (for example on the first run with an empty cache), `check` prints waiting messages to stderr before fetching crates.io metadata and the RUSTSEC advisory database, so the console does not appear frozen while waiting for the network.

### Compact table output (`--table`)

`--table` switches the no-command report and `check` to a compact `comfy-table` output with one header separator line, no vertical borders, no outer frame, and single-space padding. The `check` table has only `Crate`, `Version`, and `Warning` columns; all findings and status details for the same crate/version are integrated into the `Warning` cell. Rows are sorted by category priority: vulnerability/unsound/yanked, restricted license, unmaintained, other license findings, breaking update, requirement update, compatible update, stale, up to date, MSRV, other notices, then skipped/unavailable; ties are ordered by crate name (case-insensitive) and version. Warnings inside a `Warning` cell use the same category order, with dependency age/version details following their status label. Text and table modes report the same crates, findings, statuses, and details; only the layout differs. In the grouped text report, `License findings` and `License changes` entries are ordered by risk priority (restricted, weak copyleft, missing, unrecognized/invalid, license-file/allowed), then by crate name and version; dependency sections stay sorted by crate name and version. Updates published fewer than `--min-publish-age` days ago (matching Cargo 1.100's `registry.global-min-publish-age` cooldown; the CLI option overrides Cargo's config, and the fallback is `3`) are ignored as update targets, including their version/age hints, breaking-update notes, MSRV findings, and license changes; `--min-publish-age 0` (or Cargo config `"0"`) disables this filtering. When the locked version is also the latest version, the dependency is only reported if the release is stale (older than `--stale-days`); fresh up-to-date dependencies are omitted in both formats. If only a newer prerelease exists, the prerelease update is ignored (no dependency warning or notice). Findings from the other sections (security, license, MSRV, skipped data) still appear, and the table prints an `OK: no findings` row when nothing remains. For direct dependencies, the version is shown as `locked/requirement` (for example `0.1.17/0.1`); when the requirement exactly equals the locked version (with or without a leading `=`) only `0.1.17` is shown. `requirement: ...` is not repeated in the details. The no-command table output consists of three tables, in the same order as text (unused → direct updates/advisories → hoistable), each preceded by a title, and empty tables are omitted:
- Unused table: no header, multi-column layout to fit terminal width, one dependency name per cell, sorted by name;
- Direct dependency updates and advisories table: `Crate`, `Version`, `Warning` columns, same as `check --table`;
- Hoistable table: `Dependency`, `Source`, `Cnt`, `Details` columns, row types `HOISTABLE`, `ENFORCED`, `SYNCED` (green `nested workspace sync`), `SKIPPED`.

## Installation

```text
cargo install cargo-undep
```

After installation, invoke as a Cargo subcommand:

```text
cargo undep
```

## Quick start

```bash
# Report both unused and hoistable dependencies
cargo undep

# Check unused workspace dependencies only
cargo undep clean

# Remove unused workspace dependencies
cargo undep clean --fix

# Check hoistable member dependencies
cargo undep hoist

# Hoist member dependencies (also enforces inheritance for already-declared deps)
cargo undep hoist --fix

# Check duplicate merges and dependency tables that would be sorted
cargo undep sort

# Merge duplicate workspace dependencies and sort dependency tables
cargo undep sort --fix

# Read-only dependency health check
cargo undep check

# Include transitive dependency updates and check offline
cargo undep check --all --offline

# Compact colored tables for the no-command overview and check report
cargo undep --table
cargo undep check --table
```

## Command line options

```bash
cargo undep [OPTIONS] [COMMAND]
cargo undep [clean|hoist|sort] [--fix] [--build] [--allow-dirty]
cargo undep check [--offline] [--all] [--stale-days DAYS] [--min-publish-age DAYS] [--cache-max-age DAYS]
```

| Option | Description |
|--------|-------------|
| `clean` | Report or remove unused `[workspace.dependencies]` |
| `hoist` | Report or move compatible member dependency sources into `[workspace.dependencies]` |
| `sort` | Merge duplicate `[workspace.dependencies]`, then report or sort dependency tables by path and category |
| `check` | Read-only report of updates, staleness, MSRV, RUSTSEC advisories, and licenses |
| `--fix` | Apply changes for `clean`, `hoist`, or `sort` |
| `--build` | After `--fix` with changes, run `cargo build --all-targets` to verify |
| `--allow-dirty` | Allow `--fix` when the git work tree is dirty or git is unavailable (for `clean`, `hoist`, `sort`) |
| `--offline` | For `check`: use only cached crates.io metadata and the cached advisory database, no network |
| `--all` | For `check`: include transitive dependencies in the update report |
| `--stale-days DAYS` | For `check`: report releases older than this many days as stale (default `365`) |
| `--min-publish-age DAYS` | For `check`: ignore updates published fewer than this many days ago (matching Cargo 1.100's `min-publish-age`; `0` disables). When omitted, resolves Cargo's `registries.crates-io.min-publish-age` / `registry.global-min-publish-age` and environment variables, falling back to `3`; see [Release age, staleness, and MSRV](#release-age-staleness-and-msrv) for the full precedence |
| `--cache-max-age DAYS` | For `check`: RUSTSEC advisory database cache TTL in days (`0` maps to 24 hours); auto-offline freshness follows `--min-publish-age` |
| `--manifest-path PATH` | Path to the workspace root `Cargo.toml` |
| `--verbose` | Show dependencies skipped only because they opted out of hoisting, and extra check details (requirements, declaring members) |
| `--table` | Render the no-command overview and `check` reports as compact colored tables |
| `-h`, `--help` | Print help |
| `-V`, `--version` | Print version |

Without a command, the tool reports three categories in order: unused workspace dependencies (clean), direct dependency updates and direct security advisories (check), and hoistable member dependencies (hoist). `--fix`, `--build`, and `--allow-dirty` are accepted by `clean`, `hoist`, and `sort`; `check` is read-only and does not accept them. When run from a member directory, `hoist` only processes crates under the current directory.

Text mode prints the three sections in order; table mode (`--table`) prints three tables (unused, direct updates/advisories, hoistable), each preceded by a title, and empty tables are omitted. Tail hints are printed conditionally: `cargo undep clean --fix` when unused dependencies exist, `cargo update` when compatible updates exist, `cargo undep hoist --fix` when hoistable or nested-sync dependencies exist, and `cargo undep check` for the full check report when some check items were filtered out.

## Usage examples

### Report unused, updatable, and hoistable dependencies

```text
$ cargo undep
Unused workspace dependencies (1):
  - unused-helper (/path/to/Cargo.toml:42)

Direct dependency updates and advisories (2):
  - demo 1.0.0/^1.0 [COMPATIBLE UPDATE]
      locked(120 days), compatible: 1.2.0(5 days)
  - vuln 1.0.0 [VULNERABILITY] [RUSTSEC-XXXX-XXXX](https://rustsec.org/advisories/RUSTSEC-XXXX-XXXX.html): Demo vulnerability (patched: >= 1.2.0) [direct]

Hoistable workspace dependencies (1):
  - anyhow (version = "1.0"; 3 declarations)
      /path/to/a/Cargo.toml

Run `cargo undep clean --fix` to remove unused dependencies.
Run `cargo update` to apply compatible updates.
Run `cargo undep hoist --fix` to hoist dependencies.
```

### Check and remove unused workspace dependencies

```text
$ cargo undep clean
Unused workspace dependencies (2):
  - snmp-parser (/path/to/Cargo.toml:42)
  - unused-helper (/path/to/Cargo.toml:45)

Run `cargo undep clean --fix` to remove them.

$ cargo undep clean --fix
Unused workspace dependencies (2):
  - snmp-parser (/path/to/Cargo.toml:42)
  - unused-helper (/path/to/Cargo.toml:45)

Removed 2 unused workspace dependencies from /path/to/Cargo.toml.
```

### Check and hoist member dependencies

```text
$ cargo undep hoist
Hoistable workspace dependencies (24):
  - anyhow (version = "1.0.102"; 3 declarations)
      /path/to/conan2-rs/Cargo.toml
      /path/to/hypervectorscan-rs/hypervectorscan-sys/Cargo.toml
      /path/to/init-log4rs/Cargo.toml
  ...

Skipped dependencies (3):
  - [default-features conflict] macaddr-ouidb-support: mixed default-features
  - [default-features conflict] serde: mixed default-features
  - [version conflict] thiserror: incompatible version requirements `2.0.18` and `1.0.26`

Run `cargo undep hoist --fix` to apply these changes.

$ cargo undep hoist --fix
Hoistable workspace dependencies (24):
  ...

Updated 15 files and hoisted 24 workspace dependencies.
```

### Sort dependency tables

```text
$ cargo undep sort
Cargo.toml files to update (2):
  - /path/to/Cargo.toml
  - /path/to/member/Cargo.toml

Run `cargo undep sort --fix` to apply these changes.

$ cargo undep sort --fix
Cargo.toml files to update (2):
  - /path/to/Cargo.toml
  - /path/to/member/Cargo.toml

Updated 2 Cargo.toml files.
```

### Run a read-only dependency check

```text
$ cargo undep check
Manifest: /path/to/Cargo.toml
Mode: online; stale: 365 days; MSRV: 1.80.0; scope: direct
Advisories: /path/to/cache/advisory-db
Cache: /path/to/cache
Checked 42 crates.io packages; no files modified.

Security (1)
  - [VULNERABILITY] [RUSTSEC-2024-0001](https://rustsec.org/advisories/RUSTSEC-2024-0001.html) demo 1.0.0 Demo vulnerability (patched: >= 1.2.0) [direct]

License findings (1)
  - [RESTRICTED] gpl-crate 1.0.0 (GPL-3.0); direct

License changes (1)
  - [RESTRICTED] demo 1.0.0 -> 2.0.0: MIT -> GPL-3.0

Direct dependencies (1)
  - demo 1.0.0/^1.0 [COMPATIBLE UPDATE]
      locked(400 days), compatible: 1.2.0(30 days); overall: 2.0.0(10 days)

Notices (1)
  - [MSRV] demo 1.2.0: 1.90.0 > 1.75.0

Skipped / unavailable (1)
  - [METADATA] missing 1.0.0: not cached (offline)
```

With `--table` the same report is rendered as one compact three-column table, with all warnings for a crate/version integrated into the `Warning` column:

```text
$ cargo undep check --table
...
 Crate      Version  Warning
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 demo       1.0.0/^1.0  [VULNERABILITY] RUSTSEC-2024-0001: Demo vulnerability (patched: >= 1.2.0) [direct]; [RESTRICTED] license change to 2.0.0: MIT -> GPL-3.0; COMPATIBLE UPDATE; locked(400 days), compatible: 1.2.0(30 days); overall: 2.0.0(10 days); [MSRV] 1.90.0 > 1.75.0
 gpl-crate  1.0.0/^1.0  [RESTRICTED] GPL-3.0; direct
 missing    1.0.0    [METADATA] not cached (offline)
```

The no-command overview also supports `--table`, printing three tables:

```text
$ cargo undep --table
**Unused workspace dependencies**
────────────────────────────────
  unused-helper    shared

**Direct dependency updates and advisories**
────────────────────────────────────────────
  Crate      Version     Warning
  ─────────────────────────────────────────────────────────
  demo       1.0.0/^1.0  [VULNERABILITY] RUSTSEC-2024-0001: ... [direct]; COMPATIBLE UPDATE

**Hoistable workspace dependencies**
────────────────────────────────────
  Dependency   Source    Cnt  Details
  ─────────────────────────────────────────────────────────────
  anyhow       1.0       3             Cargo.toml
```

Empty tables are omitted. Table titles are bold and centered; a blank line separates tables. Tail hints are printed conditionally: `cargo undep clean --fix` when unused dependencies exist, `cargo update` when compatible updates exist, `cargo undep hoist --fix` when hoistable dependencies exist, and `cargo undep check` for the full check report when some check items were filtered out.

### Sorting transforms tables like this

```toml
# Before
[dependencies]
zeta = { package = "serde_json", version = "1" }
# comment for anyhow
anyhow = "1" # trailing comment
local = { path = "../local" }
clap = "4"
...

# After
[dependencies]
# --- path ---
local = { path = "../local" }
# --- command-line-interface ---
clap = "4"
# --- encoding ---
zeta = { package = "serde_json", version = "1" }
# --- rust-patterns ---
# comment for anyhow
anyhow = "1" # trailing comment
```

### Hoisting transforms member dependencies like this

```toml
# Member before
serde = { version = "1.0", features = ["derive"], optional = true }

# Member after (only source moved, attributes preserved)
serde = { workspace = true, features = ["derive"], optional = true }
```

```toml
# Workspace Cargo.toml receives the shared source
[workspace.dependencies]
serde = "1.0"
```

## Strategies

### Reference detection

A `[workspace.dependencies]` entry is considered used when a workspace member declares the same dependency key with `workspace = true` in any of these tables:

- `[dependencies]`
- `[dev-dependencies]` / `[dev_dependencies]`
- `[build-dependencies]` / `[build_dependencies]`
- `[target.'cfg(...)'.dependencies]`
- `[target.'cfg(...)'.dev-dependencies]`
- `[target.'cfg(...)'.build-dependencies]`

Both inline tables and `[dependencies.foo]` sub-tables are supported. Path dependencies within the workspace are automatically followed. `[workspace].members` glob patterns and auto-discovered path members respect `[workspace].exclude`, while explicit literal members are included even when they live under an excluded directory (matching Cargo), which is what makes pseudo-nested submodule/subtree workspaces discoverable.

### Dependency sorting

`sort` classifies each dependency in `[workspace.dependencies]` and member `[dependencies]` tables:

1. A category in the dependency's trailing comment takes priority over everything else: `snmp2 = { version = "0.5.3" } # category = network-programming`.
2. Dependencies with a `path` source go into the first `path` group.
3. Other dependencies use the first category from `cargo metadata`, normalized to the segment before `::`. For example, `development-tools::profiling` becomes `development-tools`.
4. Dependencies without a category go into the final `misc` group.

Groups are ordered as `path`, then categories alphabetically, then `misc`. Within each group, dependencies are sorted by name. A table with fewer than 10 entries is left unchanged.

Each group is preceded by a comment line:

```toml
[dependencies]
# --- path ---
local-helper = { path = "../local-helper" }
# --- encoding ---
serde = "1"
# --- misc ---
unknown-crate = "1"
```

The original declaration text is preserved while sorting. Contiguous comment lines directly above a dependency and any trailing comment on the same line move with that dependency.

#### Duplicate workspace dependencies

Duplicate keys are invalid TOML, so a root `Cargo.toml` that declares the same key twice cannot be parsed by Cargo or by the strict loader used by `clean` and `hoist`. `sort` repairs this before anything else:

- Only the root `[workspace.dependencies]` table is deduplicated. Member `[dependencies]` tables and the root package's `[dependencies]` table are sorted but never merged.
- Duplicates are merged even when the table has fewer than 10 entries; sorting still requires at least 10.
- `features` are combined as an ordered union, and compatible versions are merged using the same rules as `hoist` (`1` plus `1.2` becomes `1.2`).
- Source fields (`path`, `git`, `branch`, `tag`, `rev`, `package`, `registry`, `registry-index`) must match. Conflicting versions or sources abort the run before any file is written.
- The first entry's comments are kept. Additional comments are deduplicated and moved above the merged entry, while a `# category = ...` trailing comment stays inline so it keeps controlling classification.
- Without `--fix`, the duplicate merge is only reported. With `--fix`, the merged manifest is written first and then reloaded so `cargo metadata` categories can be applied in a second pass.

### Comment handling

When a dependency is removed, comments directly above it are removed too, as long as they are contiguous and not separated by a blank line:

```toml
[workspace.dependencies]
# This comment is removed with the dependency.
unused = "1.0"

# Both comments below are attached to also-unused, so both are removed.
# The blank line above separates them from the previous entry.
also-unused = "2.0"

used = "1.0"
```

Commented-out dependencies are preserved and act as boundaries:

```toml
[workspace.dependencies]
# snmp-parser = "0.11.0"
unused = "1.0"
```

After `--fix`, the commented-out dependency remains:

```toml
[workspace.dependencies]
# snmp-parser = "0.11.0"
```

A line is treated as a commented-out dependency when it has the form `# name = value`, where the key is a valid dependency name and the value looks like a dependency value (string, inline table, or bare number). Such a line also acts as a boundary: comments above it are not removed.

### Version compatibility

Compatible simple version requirements are merged by raising the lower bound (caret semantics):

- `1.0` + `1.2` → `1.2`
- `0.2` + `0.2.5` → `0.2.5`
- `1.0` + `2.0` → **skipped** (incompatible major)
- `0.2` + `0.3` → **skipped** (incompatible minor in 0.x)
- Mixed `default-features` → **skipped** (cannot represent both without editing member attributes)

Skipped dependencies are listed with the reason, but do not prevent other dependencies from being hoisted.

### Pseudo-nested workspaces

Cargo does not support true nested workspaces, but projects often simulate them: the parent `Cargo.toml` explicitly lists crates under a nested workspace (for example `deps/<group>/...` brought in via submodule or subtree, commonly with `exclude = ["deps"]`) as `members`, while each nested workspace has its own `[workspace]` and `[workspace.dependencies]`. `hoist` handles this automatically with no extra CLI switch:

- **Discovery**: explicit literal `members` are not filtered by `exclude`, matching Cargo, while glob expansions and auto-discovered path members still are.
- **Source lookup**: for every `workspace = true` declaration in any member dependency table (`dependencies`, `dev-dependencies`, `build-dependencies`, and target-specific tables), `hoist` walks upward from the member directory to the parent workspace root (excluding the parent root) and checks nested `[workspace]` manifests from nearest to farthest. The nearest definition wins.
- **Copying and path relocation**: the complete nested definition is copied, including `version`, `path`, `git`, `branch`, `tag`, `rev`, `package`, `features`, `default-features`, and extra attributes. A nested `path` is resolved lexically relative to the nested workspace root and rewritten relative to the parent workspace root using forward slashes without a leading `./`. The target directory is not checked for existence.
- **Merging nested definitions**: compatible definitions from multiple nested workspaces are merged with the normal hoist rules (compatible versions merged, `features` combined as an ordered deduplicated union, `default-features` and other fields must agree). Incompatible nested definitions (semantic version conflict, different `path`/`git`/`package`, `default-features`, or extra attributes) are fatal: the plan returns an error before any file is written, reporting the dependency name, conflicting values/versions, nested manifest paths, and using member manifests.
- **Parent definition already exists**: the parent definition is kept unchanged. Only incompatible semantic version requirements between the parent and nested source are fatal; compatible semantic versions are kept even when the source types differ (for example parent `path` vs nested `git`).
- **Missing source**: if neither the parent nor any nested workspace defines the inherited dependency, it is reported as skipped with `missing workspace source` (`MissingWorkspaceSource`).
- **Explicit member declarations**: when a regular member's explicit dependency shares a key with a nested source, compatible definitions are hoisted and the explicit member is rewritten as usual; conflicts keep the existing skipped behavior.
- **Writes and reporting**: synced entries are written only to the parent root `[workspace.dependencies]`; nested workspace manifests are never modified. Scoped runs from a nested member directory still write to the parent root manifest. Repeated runs are idempotent and preserve comments, formatting, and CRLF line endings. Synced entries are reported separately under `Nested workspace dependencies to sync (N):` (green `nested workspace sync` rows in table mode), and they trigger the `cargo undep hoist --fix` overview hint and `--fix` summary count.

### Dependency check

`check` is strictly read-only and self-contained: it embeds the `rustsec` advisory crate/database loader, fetches crates.io metadata with an on-disk cache, and never modifies `Cargo.toml` or `Cargo.lock`. Only a read failure of the workspace manifest, a missing or invalid `Cargo.lock`, or invalid CLI arguments return a non-zero exit code. Any individual dependency problem — missing cache entries, an unreachable network, an unavailable advisory database, unknown sources, or missing metadata — is degraded to an `unknown`/`unavailable`/`skipped` entry and the check continues.

#### Update classification

The locked version in `Cargo.lock` is the semver compatibility baseline:

- `UP TO DATE` — no newer non-yanked stable version exists.
- `COMPATIBLE UPDATE` — a newer semver-compatible stable, non-yanked version exists and the declared requirement already allows it.
- `REQUIREMENT UPDATE` — a newer semver-compatible stable, non-yanked version exists, but the declared requirement must be adjusted for Cargo to select it.
- `BREAKING UPDATE` — only a newer semver-incompatible version exists.

Each row shows both `latest compatible` (highest stable, non-yanked semver-compatible version) and `latest overall` (highest non-yanked version including prereleases). Prereleases are never selected as stable targets by default; when only a newer prerelease exists, the prerelease update is ignored and no dependency warning or notice is emitted. Yanked versions are never selected as targets; a currently yanked locked version is flagged as `YANKED` with a red-bold finding and status note. Because all non-path crates in `Cargo.lock` are part of the check for advisories, yanked versions, and licenses, those graph-wide findings are always reported even without `--all`.

#### Release age, staleness, and MSRV

The report shows the age in days of the currently locked version and of the highest non-yanked version, measured from publication date to today. Releases newer than the locked version that were published fewer than `--min-publish-age` ago are ignored as update targets, so they do not produce update rows, age/version hints, notes, MSRV findings, or license changes.

When `--min-publish-age` is omitted, `check` resolves the cooldown with the following precedence (highest first):

1. `--min-publish-age DAYS` on the command line (`0` disables filtering).
2. Environment variables: `CARGO_REGISTRIES_CRATES_IO_MIN_PUBLISH_AGE`, then `CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE`. Each overrides the corresponding config-file key.
3. Cargo configuration files: per key, `$CARGO_HOME/config.toml` (or `config`) is loaded first, then `.cargo/config.toml` / `.cargo/config` from the filesystem root down to the invocation directory (or the workspace root when invoked outside the workspace); closer directories override farther ones, and `.toml` wins over a legacy `config` in the same directory. A `registries.crates-io.min-publish-age` value takes precedence over `registry.global-min-publish-age`, regardless of which file provided each key.
4. Fallback: `3` days.

Cargo 1.100's `"N seconds|minutes|hours|days|weeks|months"` syntax (singular or plural) and `"0"` are accepted; values are converted to seconds, so sub-day cooldowns such as `"12 hours"` work. Invalid values are ignored and fall through to the next source. On Windows, the Cargo home directory comes from `CARGO_HOME`, else `%USERPROFILE%\.cargo`, else `$HOME/.cargo`.

```toml
# .cargo/config.toml
[registry]
global-min-publish-age = "7 days"
```

With the default `--stale-days 365` (or a custom value), a release older than the threshold is labeled `(stale)` in the text report and gets a stale status in the table; if the newest release itself is older than the threshold, the crate is reported as having had no new release for that long, with the concrete age in days. Both report formats keep status and age information concise: a stale up-to-date dependency is labeled `STALE` and printed as `STALE; latest: N days`; when the locked and latest versions differ it prints `locked(N days); latest <version>(M days)` or, when compatible and overall differ, `locked(N days), compatible: <compat>(A days); overall: <overall>(M days)`. Filler words (`age`, `is`, `version`) and intentional threshold internals (`stale > N days`, `no new release for > N days`) are not repeated. Project MSRV comes from `[workspace.package].rust-version` (or the root `[package].rust-version`), falling back to the current toolchain version when undeclared. If the locked version or a reported update requires a higher `rust-version` than the project MSRV, an `MSRV` finding/notice is reported.

#### RUSTSEC advisories

The advisory sweep covers every non-path package in `Cargo.lock` and reports RUSTSEC vulnerability, unsound, unmaintained, and informational notices, plus yanked locked versions. Advisory data is loaded from the cached `advisory-db` checkout (TTL derived from `--cache-max-age`, refreshed from the RUSTSEC advisory database when online and stale). If the database is unavailable, the report still completes and records the skip reason under `Skipped / unavailable`. In text mode advisory IDs are printed as Markdown links (`[RUSTSEC-YYYY-NNNN](https://rustsec.org/advisories/RUSTSEC-YYYY-NNNN.html)`); in table mode with color enabled they become clickable OSC 8 hyperlinks without affecting column widths. When a transitive finding is rendered in grouped text output (transitive security or license findings, license changes for crates not declared directly, `--all` transitive update rows, or transitive MSRV notices), an indented line directly under that finding suggests `` `cargo tree --target all -i <crate>` `` with the finding's crate name to find its reverse dependency chain; table output never prints these hints.

#### License policy

License checks also cover every non-path package in `Cargo.lock`. Each license finding is tagged `direct` or `transitive` according to whether the workspace declares the crate. The policy uses a hardcoded restricted list and weak-copyleft watch list:

- Restricted (red): strong/network copyleft (`GPL-2.0`, `GPL-3.0`, `AGPL-3.0` and variants) and non-commercial/source-available licenses (`PolyForm-Noncommercial-1.0.0`, `BUSL-1.1`, `Elastic-2.0`, `SSPL-1.0`).
- Weak copyleft (yellow): `LGPL-2.1`, `LGPL-3.0`, `MPL-2.0`, `EPL-2.0`, `CDDL-1.0` and variants.

SPDX expressions are parsed with standard precedence: `AND` triggers a finding if any operand is restricted (the worst operand determines the result), while `OR` is acceptable as long as at least one alternative is acceptable. The legacy slash form such as `MIT/Apache-2.0` is treated as `OR`. Missing license expressions, unrecognized or invalid SPDX expressions, and packages that only declare `license-file` are listed separately as needing manual review. When the license of the latest stable version differs from the locked version, a `License changes` entry is reported only if the new license does not allow closed-source commercial use (allowed/permissive new licenses are not reported); the entry records the old and new license and whether the new license is restricted.

#### Sources and non-goals

Path dependencies are ignored completely (not reported, skipped, or checked for licenses/advisories). Git and custom-registry dependencies are reported as skipped source notices (they cannot be checked against crates.io); missing metadata is reported as skipped. The MVP intentionally does not provide JSON output, automatic upgrades, custom registry authentication, or git remote inspection.

### Color and table output

Both the grouped text report and `--table` use the same semantic color rules:

- Red bold: `VULNERABILITY`, `UNSOUND`, restricted license findings and changes, and currently yanked locked versions.
- Red: license changes into a restricted (strong copyleft or non-commercial) license.
- Yellow: `UNMAINTAINED`, weak copyleft, stale releases, breaking updates, MSRV issues, and manual-review license findings.
- Cyan/blue: semver-compatible updates (`COMPATIBLE UPDATE` / `REQUIREMENT UPDATE`).
- Green: up to date (`UP TO DATE`).
- Gray: skipped, unsupported, unknown, or unavailable data.

Colors are automatically disabled when stdout is not a terminal or `NO_COLOR` is set to a non-empty value; status text labels are always printed. `--table` tables have only a single header separator line, no vertical bars, no outer frame, and single-space cell padding. In the `check` table, warnings for the same crate/version are merged into one row and rendered in the single `Warning` cell using the most severe applicable color.

### Git safety

`clean --fix` and `hoist --fix` are destructive, so they require a clean git work tree by default:

1. `git` must be available.
2. The workspace must be inside a git work tree.
3. `git status --porcelain` must be empty.

`sort --fix` only rewrites `Cargo.toml` files, so it only refuses when a `Cargo.toml` has uncommitted changes; unrelated dirty files are allowed.

If any check fails, the tool refuses to modify files and prints an error. When git is unavailable or the relevant files are dirty, pass `--allow-dirty` to proceed explicitly. Untracked files count as changes.

## License

Apache-2.0
