# cargo-undep

[English](README.md)

查找并清理 Cargo 工作区 `[workspace.dependencies]` 中未被引用的依赖，将成员 crate 中可安全共享的依赖来源提升到 `[workspace.dependencies]`，合并并排序依赖表，以及对依赖健康状态执行只读检查（更新、过期、MSRV、RUSTSEC 安全公告和许可证）。

## 主要功能

### `clean` — 查找并删除无用的工作区依赖

扫描所有工作区成员的 `workspace = true` 继承关系。未被任何成员引用的 `[workspace.dependencies]` 条目视为无用。使用 `--fix` 时，连同紧邻上方的注释一起从根 `Cargo.toml` 删除。

### `hoist` — 将成员依赖来源提升到工作区依赖

查找可以安全地在 `[workspace.dependencies]` 中只声明一次、并由成员 crate 继承的依赖。**只把来源（`version`、`path`、`git`）移到工作区层**；成员级属性（`features`、`optional`、`default-features`）保留在成员 manifest。使用 `--fix` 时，也会对已在 `[workspace.dependencies]` 中的依赖强制把成员改为 `workspace = true`（强制继承）。

自动支持伪嵌套工作区。当父工作区通过显式 `members` 列出子工作区（例如 submodule/subtree 引入的 `deps/`，通常同时设置 `exclude = ["deps"]`）中的 crate，且这些 crate 使用 `workspace = true` 继承的依赖只存在于子工作区 `[workspace.dependencies]` 时，`hoist` 会把缺失定义完整复制到父工作区根 `[workspace.dependencies]`。定义沿子工作区链由近到远查找，完整复制 version、path、git、package、features、default-features 和额外属性，并将 `path` 重写为相对父工作区根目录、使用正斜杠的路径。多个子工作区的兼容定义会合并；无法合并时在写入任何文件前报错退出。父工作区已有同名依赖时保留父定义，仅在语义化版本要求冲突时报错退出。父工作区和所有子工作区均无来源的 `workspace = true` 声明会作为跳过项报告（`missing workspace source`）。同步项在独立的 `Nested workspace dependencies to sync (N):` 段落中报告（表格模式为绿色 `nested workspace sync` 行）；只修改父工作区根 manifest，不修改子工作区 manifest。

在成员依赖行尾添加 `# hoist = false`、`# hoist = no` 或 `# hoist = skip` 可以让该依赖退出提升。此时所有成员中的这个依赖都保持不变，并在结果中列为跳过。注解可以与 `category` 组合，用逗号或分号分隔，顺序无关，例如 `# hoist = false, category = parsing`。仅因退出 hoist 而跳过的依赖默认不显示，使用 `--verbose` 查看；其他原因导致的跳过始终显示。

### `sort` — 合并重复项并按 path 和 crate 分类整理依赖表

先把根 `[workspace.dependencies]` 中的重复条目合并为一条。重复 key 属于非法 TOML，因此该修复在排序前进行，且不受表大小限制。`features` 按首次出现顺序取并集；兼容的版本要求会合并（例如 `1` 与 `1.2` 合并为 `1.2`）；`path`、`git`、`package` 等来源字段必须一致。版本或来源冲突时中止整个流程，不写入任何文件。重复项上方和行尾的注释都会保留，`# category = ...` 仍留在合并后的行尾以继续决定分类。

合并后，当 `[workspace.dependencies]` 或成员 crate 的 `[dependencies]` 依赖数不少于 10 个时，对这些表进行分类排序。依赖数少于 10 个的成员表和 `[target.'cfg(unix)'.dependencies]` 等条件依赖表本身不会排序，但其中依赖行尾的 `# category = ...` 注释仍会用于确定 `[workspace.dependencies]` 中同名依赖的分类，并复制到 workspace 条目上（workspace 已有分类注释时保留原注释）。path 依赖排在第一组；其他依赖按 crate 的第一个 category 分组；没有 category 的依赖放入最后的 `misc` 组。如果依赖行尾注释指定了 `# category = ...`，则该类别优先级最高。每组前增加注释行，组内按名称排序。依赖正上方连续的多行注释以及依赖行尾注释会随该依赖一起移动。成员 `[dependencies]` 和根包 `[dependencies]` 只排序，不去重。

### `check` — 只读依赖健康检查

报告过期的直接依赖、发布年龄与长期未更新情况、MSRV 兼容性、覆盖 `Cargo.lock` 依赖图的 RUSTSEC 安全公告、许可证发现与许可证变化，以及 MVP 通知（锁定的当前版本被 yanked、不支持的来源（git、自定义 registry）和缺少元数据）。path 来源的 crate 会被完全忽略（它们是本地/工作区包，而不是 registry 依赖）。`check` 不会写入 `Cargo.toml` 或 `Cargo.lock`；只有工作区无法读取、`Cargo.lock` 缺失或无效、参数错误等致命错误才返回非零退出码。发现安全公告、受限许可证、过期版本或数据不可用等问题会照常报告，并且仍以成功状态退出。

默认只为直接依赖生成更新行；加上 `--all` 后传递依赖的更新信息也会纳入报告。安全公告、yanked 版本和许可证检查始终覆盖 `Cargo.lock` 中的全部非 path 包。元数据从 crates.io 获取并缓存到本地缓存目录（可用 `CARGO_UNDEP_CACHE_DIR` 覆盖）。抓取前 `check` 会检查本地缓存：当公告数据库和 `Cargo.lock` 中每个 registry 包的元数据都已存在，且最旧缓存条目的年龄小于自动 offline 的新鲜度窗口时，会自动切换到 offline 模式，跳过全部网络请求，并输出 `Data: cached N days ago; auto offline (< N days)`（不足 1 天时为 `less than 1 day ago`）；该窗口跟随 `--min-publish-age`（经 Cargo 配置解析，默认 3 天回退；`--min-publish-age 0` 禁用自动 offline）。如果缓存元数据中缺少某个锁定版本，`check` 会忽略缓存 TTL 对该 crate 的元数据强制重新拉取一次（显式 `--offline` 仍不会联网）。使用 `--offline` 可强制 offline（即使缓存缺失或过期也直接报告缺失数据为 skipped/unavailable）；`--cache-max-age` 仅控制 RUSTSEC 公告数据库的缓存 TTL（`0` 映射 24 小时）。需要联网抓取时（例如首次运行且缓存为空），`check` 会在抓取 crates.io 元数据和 RUSTSEC 公告数据库前向 stderr 输出等待提示，避免控制台看起来像卡住。

### 紧凑表格输出（`--table`）

`--table` 会把无命令的报告和 `check` 输出切换为紧凑的 `comfy-table` 表格：仅表头下方一条分隔线，没有竖线和外框，单元格使用单空格 padding。`check` 表格只保留 `Crate`、`Version`、`Warning` 三列，同一 crate/version 的所有发现与状态信息都会整合进 `Warning` 单元格。表格行按类别优先级排序：漏洞/unsound/yanked、受限许可证、停止维护、其他许可证问题、破坏性更新、requirement 更新、兼容更新、过期、已是最新、MSRV、其他通知，最后是跳过/不可用；同一类别内按 crate 名（不区分大小写）和版本排序。`Warning` 单元格内的多条警告也按相同类别顺序排列，依赖的年龄/版本详情紧随对应状态标签。文本模式与表格模式报告相同的 crate、发现、状态与详情，只是表现形式不同。分组文本报告中，`License findings` 和 `License changes` 条目按风险优先级（受限、弱 copyleft、缺失、无法识别/无效、license-file/allowed）再按 crate 名和版本排序；依赖章节保持按 crate 名和版本排序。发布不足 `--min-publish-age` 天的版本（对应 Cargo 1.100 的 `registry.global-min-publish-age` 冷却机制；命令行选项会覆盖 Cargo 配置，未配置时回退到 `3`）会被忽略，不作为更新目标，也不会产生版本/年龄提示、breaking 备注、MSRV 发现或许可证变更；`--min-publish-age 0`（或 Cargo 配置 `"0"`）可禁用该过滤。当锁定版本与最新版本相同时，只有该发布已过期（超过 `--stale-days`）才报告依赖；新鲜且已是最新的依赖在两种格式中都会被省略。如果只有更新的 prerelease，则忽略该 prerelease 更新（不报告依赖告警或通知）。其他分类的发现（安全公告、许可证、MSRV、跳过数据）仍会出现在报告中；如果没有任何剩余行，表格会输出 `OK: no findings`。对于直接依赖，版本显示为 `locked/requirement`（例如 `0.1.17/0.1`）；如果 requirement 与锁定版本精确相等（带或不带前导 `=`），则只显示 `0.1.17`。详情中不再重复 `requirement: ...`。无命令表格输出为三个表格，顺序与文本相同（未用依赖 → 直接依赖更新与公告 → 可提升依赖），每个表格前有标题名称，空表格不显示：
- 未用依赖表：无表头，按终端宽度自动分多列，每个 cell 仅一个依赖名称，按名称排序；
- 直接依赖更新与公告表：`Crate`、`Version`、`Warning` 三列，与 `check --table` 相同；
- 可提升依赖表：`Dependency`、`Source`、`Cnt`、`Details` 四列，行类型为 `HOISTABLE`、`ENFORCED`、`SYNCED`（绿色 `nested workspace sync`）、`SKIPPED`。

## 安装

```text
cargo install cargo-undep
```

安装后可通过 Cargo 子命令调用：

```text
cargo undep
```

## 快速开始

```bash
# 同时报告无用依赖和可提升依赖
cargo undep

# 只检测无用工作区依赖
cargo undep clean

# 删除无用工作区依赖
cargo undep clean --fix

# 只检测可提升的成员依赖
cargo undep hoist

# 提升成员依赖（同时强制继承已声明的依赖）
cargo undep hoist --fix

# 检测重复项合并和需要排序的依赖表
cargo undep sort

# 合并重复的工作区依赖并对依赖表分类排序
cargo undep sort --fix

# 只读依赖健康检查
cargo undep check

# 包含传递依赖更新并离线检查
cargo undep check --all --offline

# 无命令概览和 check 报告的紧凑彩色表格
cargo undep --table
cargo undep check --table
```

## 命令行参数

```bash
cargo undep [OPTIONS] [COMMAND]
cargo undep [clean|hoist|sort] [--fix] [--build] [--allow-dirty]
cargo undep check [--offline] [--all] [--stale-days DAYS] [--min-publish-age DAYS] [--cache-max-age DAYS]
```

| 参数 | 说明 |
|------|------|
| `clean` | 检测或删除无用的 `[workspace.dependencies]` |
| `hoist` | 检测或将成员 crate 中可共享的依赖来源提升到 `[workspace.dependencies]` |
| `sort` | 合并重复的 `[workspace.dependencies]`，再按 path 和 category 检测或排序依赖表 |
| `check` | 只读报告更新、过期、MSRV、RUSTSEC 安全公告和许可证 |
| `--fix` | 对 `clean`、`hoist` 或 `sort` 应用修改 |
| `--build` | 在 `--fix` 有文件修改后，运行 `cargo build --all-targets` 验证 |
| `--allow-dirty` | 允许在 git 工作区有未提交修改或 git 不可用时执行 `--fix`（用于 `clean`、`hoist`、`sort`） |
| `--offline` | 用于 `check`：只使用缓存的 crates.io 元数据和公告数据库，不联网 |
| `--all` | 用于 `check`：将传递依赖更新信息纳入报告 |
| `--stale-days DAYS` | 用于 `check`：将早于该天数的发布标记为过期（默认 `365`） |
| `--min-publish-age DAYS` | 用于 `check`：忽略发布不足该天数的更新（命名对应 Cargo 1.100 的 `min-publish-age`；`0` 禁用）。未指定时读取 Cargo 的 `registries.crates-io.min-publish-age` 或 `registry.global-min-publish-age` 以及环境变量，未配置则回退到 `3`；完整优先级见[发布年龄、长期无新版本与 MSRV](#发布年龄长期无新版本与-msrv) |
| `--cache-max-age DAYS` | 用于 `check`：RUSTSEC 公告数据库缓存 TTL 的天数（`0` 映射 24 小时）；自动 offline 的新鲜度跟随 `--min-publish-age` |
| `--manifest-path PATH` | 指定工作区根 `Cargo.toml` |
| `--verbose` | 显示仅因退出 hoist 而跳过的依赖，以及 check 的额外细节（版本要求、声明成员） |
| `--table` | 将无命令概览和 `check` 报告渲染为紧凑彩色表格 |
| `-h`, `--help` | 打印帮助 |
| `-V`, `--version` | 打印版本 |

不指定命令时，工具按顺序同时报告三类信息：工作区无用依赖（clean）、需要更新的直接依赖及直接依赖的安全公告（check）、可以提升的成员依赖（hoist）。`--fix`、`--build`、`--allow-dirty` 由 `clean`、`hoist`、`sort` 接受；`check` 是只读命令，不接受这些参数。在非工作区根目录运行 `hoist` 时，只处理当前目录下的 crate。

文本模式按顺序输出三个部分；表格模式（`--table`）输出三个表格（无用依赖表、直接依赖更新与公告表、可提升依赖表），空表格不显示。每个表格前有标题名称。末尾按条件给出提示：有无用依赖时提示 `cargo undep clean --fix`，有兼容更新时提示 `cargo update`，有可提升或嵌套同步依赖时提示 `cargo undep hoist --fix`，有过滤的检查项时提示 `cargo undep check` 查看完整列表。

## 用法示例

### 同时报告无用依赖、可更新依赖和可提升依赖

以下输出保留工具实际的英文输出。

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

### 只检测无用依赖

```text
$ cargo undep clean
Unused workspace dependencies (2):
  - snmp-parser (/path/to/Cargo.toml:42)
  - unused-helper (/path/to/Cargo.toml:45)

Run `cargo undep clean --fix` to remove them.
```

### 清理无用依赖

```text
$ cargo undep clean --fix
Unused workspace dependencies (2):
  - snmp-parser (/path/to/Cargo.toml:42)
  - unused-helper (/path/to/Cargo.toml:45)

Removed 2 unused workspace dependencies from /path/to/Cargo.toml.
```

### 只检测可提升依赖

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
```

### 提升依赖

```text
$ cargo undep hoist --fix
Hoistable workspace dependencies (24):
  ...

Updated 15 files and hoisted 24 workspace dependencies.
```

### 对依赖表排序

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

### 执行只读依赖检查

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

加上 `--table` 后同一份报告会渲染为一张紧凑的三列表格，同一 crate/version 的告警会整合到 `Warning` 列中：

```text
$ cargo undep check --table
...
 Crate      Version  Warning
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 demo       1.0.0/^1.0  [VULNERABILITY] RUSTSEC-2024-0001: Demo vulnerability (patched: >= 1.2.0) [direct]; [RESTRICTED] license change to 2.0.0: MIT -> GPL-3.0; COMPATIBLE UPDATE; locked(400 days), compatible: 1.2.0(30 days); overall: 2.0.0(10 days); [MSRV] 1.90.0 > 1.75.0
 gpl-crate  1.0.0/^1.0  [RESTRICTED] GPL-3.0; direct
 missing    1.0.0    [METADATA] not cached (offline)
```

无命令概览同样支持 `--table`，输出三个表格：

```text
$ cargo undep --table
**未用依赖**
────────────────────────────────
  unused-helper    shared

**直接依赖更新与公告**
────────────────────────────────────────────
  Crate      Version     Warning
  ─────────────────────────────────────────────────────────
  demo       1.0.0/^1.0  [VULNERABILITY] RUSTSEC-2024-0001: ... [direct]; COMPATIBLE UPDATE

**可提升依赖**
────────────────────────────────────
  Dependency   Source    Cnt  Details
  ─────────────────────────────────────────────────────────────
  anyhow       1.0       3             Cargo.toml
```

空表格不显示。表格标题加粗居中，表格之间用空行分隔。末尾按条件给出提示：有无用依赖时提示 `cargo undep clean --fix`，有兼容更新时提示 `cargo update`，有可提升或嵌套同步依赖时提示 `cargo undep hoist --fix`，有过滤的检查项时提示 `cargo undep check` 查看完整列表。

### 排序前后对比

```toml
# 修改前
[dependencies]
zeta = { package = "serde_json", version = "1" }
# anyhow 上方的注释
anyhow = "1" # 行尾注释
local = { path = "../local" }
clap = "4"
...

# 修改后
[dependencies]
# --- path ---
local = { path = "../local" }
# --- command-line-interface ---
clap = "4"
# --- encoding ---
zeta = { package = "serde_json", version = "1" }
# --- rust-patterns ---
# anyhow 上方的注释
anyhow = "1" # 行尾注释
```

### 提升前后对比

```toml
# 修改前（成员）
serde = { version = "1.0", features = ["derive"], optional = true }

# 修改后（只移动来源，保留成员属性）
serde = { workspace = true, features = ["derive"], optional = true }
```

```toml
# 工作区根 Cargo.toml 获得共享来源
[workspace.dependencies]
serde = "1.0"
```

## 策略

### 引用判定规则

当工作区成员在以下任意表中以 `workspace = true` 声明同名依赖时，该 `[workspace.dependencies]` 条目视为被引用：

- `[dependencies]`
- `[dev-dependencies]` / `[dev_dependencies]`
- `[build-dependencies]` / `[build_dependencies]`
- `[target.'cfg(...)'.dependencies]`
- `[target.'cfg(...)'.dev-dependencies]`
- `[target.'cfg(...)'.build-dependencies]`

同时支持 inline table 和 `[dependencies.foo]` 子表写法。工作区内的 path 依赖会自动纳入成员继续扫描。`[workspace].members` 的 glob 展开和自动发现的 path 成员会应用 `[workspace].exclude`，而显式字面量成员即使位于 excluded 目录下也会被包含（与 Cargo 一致），因此伪嵌套的 submodule/subtree 工作区可以被正确发现。

### 依赖排序规则

`sort` 对 `[workspace.dependencies]` 和成员 `[dependencies]` 中的每个依赖分类：

1. 依赖行尾注释中指定的 category 优先级最高，例如 `snmp2 = { version = "0.5.3" } # category = network-programming`。
2. 带 `path` 来源的依赖排在第一组 `path`。
3. 其他依赖使用 `cargo metadata` 提供的第一个 category，并只保留 `::` 之前的部分。例如 `development-tools::profiling` 归为 `development-tools`。
4. 没有 category 的依赖放入最后一组 `misc`。

组顺序为 `path`、按字母排序的 category、最后的 `misc`。组内按依赖名称排序。依赖数少于 10 个的表不做修改。

每组前会增加一行注释：

```toml
[dependencies]
# --- path ---
local-helper = { path = "../local-helper" }
# --- encoding ---
serde = "1"
# --- misc ---
unknown-crate = "1"
```

排序时会保留依赖原有的声明文本。依赖正上方连续的多行注释以及同一行末尾的注释都会随依赖一起移动。

#### 重复的工作区依赖

重复 key 属于非法 TOML，因此同一个 key 在根 `Cargo.toml` 中声明两次时，Cargo 以及 `clean`、`hoist` 使用的严格加载器都无法解析。`sort` 会优先修复这个问题：

- 只对根 `[workspace.dependencies]` 去重；成员 `[dependencies]` 和根包 `[dependencies]` 只排序，不合并。
- 即使表内不足 10 个依赖也会去重；排序仍然要求至少 10 个。
- `features` 按顺序取并集；兼容版本使用与 `hoist` 相同的规则合并（`1` 加 `1.2` 得到 `1.2`）。
- 来源字段（`path`、`git`、`branch`、`tag`、`rev`、`package`、`registry`、`registry-index`）必须一致。版本或来源冲突时在写入任何文件前中止。
- 保留第一条的前置注释；其余注释去重后移到合并条目上方，`# category = ...` 行尾注释保留在原行，继续影响分类。
- 不带 `--fix` 时只报告合并计划；带 `--fix` 时先写入合并结果，再重新加载并通过 `cargo metadata` 获取 category 进行第二次排序。

### 注释处理规则

删除依赖时，紧邻上方的连续注释也会被删除；如果中间存在空行，则不会删除：

```toml
[workspace.dependencies]
# 这个注释会随依赖一起删除
unused = "1.0"

# 下面两行注释都紧邻 also-unused，因此都会删除
# 上一行空行将它们与前一个依赖分隔开
also-unused = "2.0"

used = "1.0"
```

被注释掉的依赖会保留，并作为扫描边界：

```toml
[workspace.dependencies]
# snmp-parser = "0.11.0"
unused = "1.0"
```

执行 `--fix` 后，被注释的依赖保留：

```toml
[workspace.dependencies]
# snmp-parser = "0.11.0"
```

当一行满足 `# name = value` 形式，其中 key 是合法依赖名，value 看起来像依赖值（字符串、inline table 或裸数字）时，会被视为“被注释的依赖”。这类行同时作为扫描边界：它以及它上方的注释都不会被删除。

### 版本兼容判定

可兼容的简单版本要求会合并，并提高最低版本（caret 语义）：

- `1.0` + `1.2` → `1.2`
- `0.2` + `0.2.5` → `0.2.5`
- `1.0` + `2.0` → **跳过**（主版本不兼容）
- `0.2` + `0.3` → **跳过**（0.x 次版本不兼容）
- `default-features` 不一致 → **跳过**（Cargo 无法在不修改成员属性的情况下同时表达两种值）

被跳过的依赖会列出原因，但不会阻止其他依赖被提升。

### 伪嵌套工作区

Cargo 不支持真正的嵌套工作区，但实际项目常通过伪嵌套方式管理：父 `Cargo.toml` 显式把嵌套工作区下的 crate（例如通过 submodule/subtree 引入的 `deps/<group>/...`，通常同时设置 `exclude = ["deps"]`）列为 `members`，而每个嵌套工作区拥有自己的 `[workspace]` 和 `[workspace.dependencies]`。`hoist` 会自动处理，无需新增 CLI 开关：

- **成员发现**：显式字面量 `members` 不受 `exclude` 过滤（与 Cargo 一致）；glob 展开和自动发现的 path 成员仍受 `exclude` 过滤。
- **来源查找**：对成员所有依赖表（`dependencies`、`dev-dependencies`、`build-dependencies` 及 target 专用表）中的 `workspace = true`，从成员目录向上遍历到父工作区根目录（不包含父根），按由近到远检查嵌套 `[workspace]` manifest，最近的定义优先。
- **复制与 path 重定位**：完整复制嵌套定义，包括 `version`、`path`、`git`、`branch`、`tag`、`rev`、`package`、`features`、`default-features` 及额外属性。嵌套 `path` 先相对子工作区根做词法规范化，再重写为相对父工作区根、正斜杠且不带 `./` 前缀的路径；不校验目标目录是否存在。
- **多个嵌套定义合并**：沿用普通 hoist 规则（兼容版本合并、`features` 有序去重并集、`default-features` 和其他字段必须一致）。无法合并的嵌套定义（语义化版本冲突、`path`/`git`/`package` 不同、`default-features` 或额外属性冲突）是致命错误：在写入任何文件前返回错误，并包含依赖名、冲突值/版本、嵌套 manifest 路径和使用成员 manifest。
- **父工作区已有定义**：保留父定义不覆盖。仅父/子语义化版本要求不兼容时致命报错；语义化版本兼容时即使来源类型不同（例如父 `path` 与子 `git`）也保留父定义。
- **缺失来源**：父工作区和所有嵌套工作区均无定义时，作为 skipped 报告 `missing workspace source`（`MissingWorkspaceSource`）。
- **普通成员显式声明**：普通成员的显式依赖与嵌套来源同名时，兼容则按原逻辑提升并改写成员；冲突保持现有 skipped 行为。
- **写入与报告**：同步项只写入父工作区根 `[workspace.dependencies]`，绝不修改嵌套工作区 manifest。从嵌套成员目录 scoped 运行仍写入父根 manifest。重复运行保持幂等，并保留注释、格式和 CRLF 行尾。同步项在独立的 `Nested workspace dependencies to sync (N):` 段落报告（表格模式为绿色 `nested workspace sync` 行），并触发总览中的 `cargo undep hoist --fix` 提示及 `--fix` 统计数量。

### 依赖检查（check）

`check` 严格只读且自包含：内嵌 `rustsec` 公告 crate/数据库加载器，抓取 crates.io 元数据并写入磁盘缓存，绝不修改 `Cargo.toml` 或 `Cargo.lock`。只有工作区 manifest 读取失败、`Cargo.lock` 缺失或无效、CLI 参数错误才返回非零退出码。任何单个依赖的问题（缓存缺失、网络不可达、公告数据库不可用、来源未知或元数据缺失）都会逐项降级为 `unknown`/`unavailable`/`skipped` 条目，检查继续进行。

#### 更新分类

以 `Cargo.lock` 中锁定的版本作为 semver 兼容性基线：

- `UP TO DATE` — 不存在更新的、未被 yanked 的稳定版本。
- `COMPATIBLE UPDATE` — 存在更新的 semver 兼容稳定非 yanked 版本，且当前声明的 version requirement 已允许该版本。
- `REQUIREMENT UPDATE` — 存在更新的 semver 兼容稳定非 yanked 版本，但需要调整声明中的 requirement，Cargo 才会选择它。
- `BREAKING UPDATE` — 只存在更新的 semver 不兼容版本。

每一行同时展示 `latest compatible`（最高的稳定、非 yanked、semver 兼容版本）和 `latest overall`（包含 prerelease 的最高非 yanked 版本）。默认不把 prerelease 作为稳定更新目标；如果只有更新的 prerelease，则忽略该更新，不报告依赖告警或通知。yanked 版本不会作为目标版本；当前锁定的版本被 yanked 时会以红色的 `YANKED` 发现和状态说明单独告警。由于安全公告、yanked 版本和许可证检查始终覆盖 `Cargo.lock` 中的全部非 path 包，即使不加 `--all`，这些覆盖整个依赖图的发现也会报告。

#### 发布年龄、长期无新版本与 MSRV

报告展示当前锁定版本和最高非 yanked 版本从发布日至今天的天数。比锁定版本更新、但发布不足 `--min-publish-age` 的版本会被忽略，不作为更新目标，因此不会产生更新行、年龄/版本提示、备注、MSRV 发现或许可证变更。

未指定 `--min-publish-age` 时，`check` 按以下优先级解析冷却期（从高到低）：

1. 命令行 `--min-publish-age DAYS`（单位天；`0` 禁用过滤）。
2. 环境变量：`CARGO_REGISTRIES_CRATES_IO_MIN_PUBLISH_AGE` 优先于 `CARGO_REGISTRY_GLOBAL_MIN_PUBLISH_AGE`，它们分别覆盖配置文件中对应的键。
3. Cargo 配置文件：按具体键分别处理，先读取 `$CARGO_HOME/config.toml`（或 `config`），再从文件系统根目录向下逐级读取到调用目录（在目录中调用时）或工作区根目录（在工作区外调用时）的 `.cargo/config.toml` / `.cargo/config`；越靠近调用目录的配置优先级越高，同目录下 `.toml` 优先于旧式 `config`。只要任意来源设置了 `registries.crates-io.min-publish-age`，它都会覆盖 `registry.global-min-publish-age`。
4. 默认值：`3` 天。

接受 Cargo 1.100 的 `"N seconds|minutes|hours|days|weeks|months"`（单复数均可）和 `"0"` 语法，内部统一换算为秒，因此 `"12 hours"` 这类不足一天的冷却期也会生效；无效值会被忽略并继续回退到下一优先级。Windows 下 Cargo home 依次取 `CARGO_HOME`、`%USERPROFILE%\.cargo`、`$HOME/.cargo`。

```toml
# .cargo/config.toml
[registry]
global-min-publish-age = "7 days"
```

默认 `--stale-days 365`（或自定义值）：超过阈值的发布在文本报告中标记为 `(stale)`，在表格中显示 stale 状态；如果最新发布本身也早于阈值，会报告该 crate 已超过该天数没有新版本，并显示具体天数。两种报告格式都会精简状态与年龄信息：已过期且已是最新时标记为 `STALE`，输出 `STALE; latest: N days`；当前版本与最新版本不同时输出 `locked(N days); latest <version>(M days)`，compatible 与 overall 不同时输出 `locked(N days), compatible: <compat>(A days); overall: <overall>(M days)`。没有信息量的词（`age`、`is`、`version`）以及内部阈值措辞（`stale > N days`、`no new release for > N days`）不会重复出现。项目 MSRV 取自 `[workspace.package].rust-version`（或根 `[package].rust-version`），未声明时回退到当前工具链版本。如果当前锁定版本或可更新版本要求比项目 MSRV 更高的 `rust-version`，会报告 `MSRV` 发现/通知。

#### RUSTSEC 安全公告

安全公告扫描覆盖 `Cargo.lock` 中的每个非 path 包，报告 RUSTSEC 的 vulnerability、unsound、unmaintained、informational 通知，以及被 yanked 的锁定版本。公告数据从缓存的 `advisory-db` 目录加载（TTL 跟随 `--cache-max-age`；在线且缓存过期时从 RUSTSEC 公告数据库刷新）。数据库不可用时检查仍会完成，并在 `Skipped / unavailable` 中记录跳过原因。文本模式下公告 ID 会直接输出为 Markdown 链接（`[RUSTSEC-YYYY-NNNN](https://rustsec.org/advisories/RUSTSEC-YYYY-NNNN.html)`）；启用颜色的表格模式则显示为可点击的 OSC 8 超链接，且不影响列宽计算。当分组文本输出中的每条间接依赖问题（间接依赖的安全公告或许可证发现、非直接声明 crate 的许可证变化、`--all` 的间接依赖更新行或间接依赖的 MSRV 通知）渲染后，会在该条目下方缩进另起一行，提示执行 `` `cargo tree --target all -i <crate>` ``（替换为该条目的 crate 名称）查找其反向依赖链；表格输出不会显示这些提示。

#### 许可证策略

许可证检查同样覆盖 `Cargo.lock` 中的每个非 path 包。每条许可证发现都会根据该 crate 是否由工作区直接声明而标注 `direct` 或 `transitive`。策略使用硬编码的受限名单和弱 copyleft 观察名单：

- 受限（红色）：强/网络 copyleft（`GPL-2.0`、`GPL-3.0`、`AGPL-3.0` 及其变体）和非商用/源码可用许可证（`PolyForm-Noncommercial-1.0.0`、`BUSL-1.1`、`Elastic-2.0`、`SSPL-1.0`）。
- 弱 copyleft（黄色）：`LGPL-2.1`、`LGPL-3.0`、`MPL-2.0`、`EPL-2.0`、`CDDL-1.0` 及其变体。

SPDX 表达式按标准优先级解析：`AND` 中任一项受限即告警（取最差项作为结果），`OR` 只要存在可接受的替代项就不告警。旧式斜杠写法（如 `MIT/Apache-2.0`）按 `OR` 处理。缺失 license 表达式、无法识别/无效的 SPDX 表达式，以及只声明 `license-file` 的包会单独列出并要求人工确认。当最新稳定版本的许可证与锁定版本不同时，只有新许可证不允许闭源商用（不是 allowed/permissive 类型）才会报告 `License changes` 条目；条目会记录新旧许可证以及新许可证是否受限。

#### 来源与非目标

path 依赖会被完全忽略（不报告、不列为 skipped，也不做许可证/安全公告检查）。git 和自定义 registry 依赖会列为跳过的来源通知（无法针对 crates.io 检查）；缺失元数据列为 skipped。MVP 不提供 JSON 输出、自动升级、自定义 registry 鉴权或 git 远端检查。

### 颜色与表格输出

分组文本报告和 `--table` 使用相同的语义颜色规则：

- 红色粗体：`VULNERABILITY`、`UNSOUND`、受限许可证发现与变化，以及当前版本被 yanked。
- 红色：许可证变为受限类型（强 copyleft 或非商用）。
- 黄色：`UNMAINTAINED`、弱 copyleft、版本过期、breaking 更新、MSRV 问题和需人工确认的许可证发现。
- 青色/蓝色：存在 semver 兼容更新（`COMPATIBLE UPDATE` / `REQUIREMENT UPDATE`）。
- 绿色：已是最新（`UP TO DATE`）。
- 灰色：跳过、不支持、未知或不可用。

stdout 不是终端或 `NO_COLOR` 为非空值时自动禁用颜色；状态文字标签始终输出。`--table` 表格仅表头下方一条分隔线，无竖线、无外框，单元格使用单空格 padding。`check` 表格中同一 crate/version 的告警会合并为一行，在唯一的 `Warning` 单元格中展示，并使用其中最高严重级别的颜色。

### Git 安全策略

`clean --fix` 和 `hoist --fix` 会修改文件，因此默认要求 git 工作区干净：

1. 必须存在 `git`。
2. 工作区必须位于 git 仓库内。
3. `git status --porcelain` 输出必须为空。

`sort --fix` 只修改 `Cargo.toml`，因此只有当某个 `Cargo.toml` 有未提交修改时才会拒绝执行；其他文件的未提交修改不影响排序。

任一检查失败时，工具会拒绝修改文件并报错。如果 git 不可用或相关文件有修改，需显式传入 `--allow-dirty`。未跟踪文件也会被视为 dirty。

## 许可证

Apache-2.0
