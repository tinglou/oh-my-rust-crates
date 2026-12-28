# 伪嵌套工作区依赖提升计划

## 背景

Cargo 不支持真正的嵌套工作区，但实际项目会用伪嵌套方式管理：

- 父工作区根 `Cargo.toml` 显式列出 `deps/...` 下的 crate 作为 `members`，同时通常使用 `exclude = ["deps"]`。
- `deps/<group>` 是独立 git repo（通过 submodule/subtree 引入），自身带有完整 `[workspace]` 和 `[workspace.dependencies]`。
- 子工作区中的 crate 大量使用 `workspace = true` 继承依赖。
- 父工作区可能缺少这些依赖在子工作区中的定义，或在需要提升时只存在于子工作区。

参考项目：`E:\workspace\axescan`。

## 已确认决策

| 项目 | 决策 |
|---|---|
| 子工作区之间无法合并的定义冲突 | 报错退出，不写入任何文件；错误包含依赖名、冲突来源路径和具体值 |
| 父工作区已有同名依赖，子工作区源与父兼容 | 保留父工作区定义，不覆盖、不合并 |
| 父工作区已有同名依赖，子工作区源与父语义化版本冲突 | 报错退出；语义化版本兼容（包括来源类型不同但版本兼容）时保留父定义 |
| 父工作区和所有子工作区都无 `workspace = true` 源 | 作为 skipped 报告 `MissingWorkspaceSource` |
| 从子工作区复制字段 | 复制完整依赖定义，包含 version/path/git/package/features/default-features 等语义字段 |
| 多个子工作区定义兼容时的合并 | 沿用现有 hoist 规则：兼容版本合并、features 有序去重并集、default-features 必须一致 |
| 普通成员显式依赖与嵌套来源同名且冲突 | 保持现有 skipped 报告行为 |
| 子工作区成员普通显式依赖提升目标 | 保持现状，仍提升到父工作区根 `[workspace.dependencies]` |
| 成员子目录 scoped 运行 | 仍同步到父工作区根 manifest（与现有 scoped hoist 行为一致） |
| CLI 开关 | 自动启用，不新增参数 |
| 嵌套层级查找 | 沿子工作区链由近到远查找，最近定义优先 |
| 报告分类 | 新增独立 `synced` 分类，与 `hoisted`、`enforced` 区分 |
| 模块拆分 | 拆为 `src/hoist/{mod,parse,merge,render,nested}.rs` |
| path 输出格式 | 相对父工作区根目录、正斜杠、不保留 `./` |
| path 目标存在性 | 不校验重定位后的目录是否真实存在，仅做词法规范化 |
| 写入范围 | 只改父工作区根 manifest 及原有需要改写的普通成员 manifest；不修改子工作区 manifest |

## 总体设计

### 1. 工作区成员发现

修复 `workspace.rs::discover_members`，使显式字面量成员不因 `exclude` 被过滤，与 Cargo 语义一致：

- 显式非 glob 成员：不受 `exclude` 过滤。
- glob 展开结果：受 `exclude` 过滤。
- 自动发现的 path 依赖成员：受 `exclude` 过滤。

### 2. hoist 目录模块

```text
src/hoist/
├── mod.rs        # HoistPlan/SyncedDependency 等对外类型、plan/plan_scoped 总编排
├── parse.rs      # 依赖表遍历、声明解析、Source/WorkspaceDepDef、TOML 改写辅助
├── merge.rs      # Group 合并规则、版本合并、冲突判定
├── render.rs     # workspace item 渲染、source 描述、路径格式化与相对路径计算
└── nested.rs     # 嵌套工作区发现、子工作区依赖读取、path 重定位、同步候选收集与致命冲突检查
```

`manifest.rs` 继续通过 `pub(crate)` 重导出使用 `merge_versions`。

### 3. 嵌套工作区发现

对每个父工作区成员 manifest：

1. 从成员目录向上遍历，直到父工作区根目录（不包含父根）。
2. 找到所有包含 `[workspace]` 的 `Cargo.toml`，按由近到远排列。
3. 读取每个子工作区的 `[workspace.dependencies]` 并缓存。

### 4. 同步候选收集

遍历嵌套成员所有依赖表（dependencies、dev-dependencies、build-dependencies、target 专用）中的 `workspace = true`：

1. 沿子工作区链由近到远查找同名依赖定义。
2. 将子工作区依赖标准化到父工作区坐标：
   - `path` 先相对子工作区根目录解析并做词法规范化；
   - 再重新计算为相对父工作区根目录的路径。
3. 若父工作区已有同名依赖：
   - 解析父定义并与子定义做兼容性检查；
   - 兼容则保留父定义；
   - 不兼容则返回错误，终止整个 plan。
4. 若父工作区没有：
   - 汇总多个子工作区/成员的定义；
   - 定义兼容则合并为一个同步项；
   - 定义冲突则返回错误，终止整个 plan，不写入任何文件。
5. 若父工作区和所有子工作区均无定义：
   - 记录 `MissingWorkspaceSource`，进入 skipped 报告。

### 5. 写入父工作区

- 使用 `toml_edit` 在父工作区 `[workspace.dependencies]` 插入同步项。
- 新增项按名称排序插入。
- 保持既有注释、格式和 CRLF 行尾。
- `SyncedDependency` 不触发成员 manifest 改写；`workspace = true` 声明保持不变。
- 如果某 key 同时存在普通成员显式声明与嵌套来源，合并规则统一后：
  - 兼容：父工作区写入合并定义，显式声明成员按原逻辑改写，归入 `hoisted`；
  - 冲突：按现有普通成员冲突规则 skipped。

### 6. 报告与输出

- `HoistPlan` 新增 `synced: Vec<SyncedDependency>`。
- `SyncedDependency` 包含：名称、写入父工作区后的 source 描述、声明次数、使用成员 manifest、来源子工作区 manifest。
- 文本模式新增 `Nested workspace dependencies to sync (N):` 段落。
- 表格模式新增对应行，标注嵌套子工作区来源。
- 默认总览中 `synced` 项也触发 `cargo undep hoist --fix` 提示。
- `--fix` 结果统计包含同步项数量。

## 分阶段执行计划

### 阶段 1：修复工作区成员发现（已完成）

- [x] 修改 `workspace.rs::discover_members`：显式成员不受 `exclude` 过滤，glob/自动发现仍受过滤。
- [x] 新增测试：显式成员位于 excluded 目录仍被发现；glob 匹配到 excluded 目录被跳过。
- [x] 验收：`cargo test -p cargo-undep workspace::tests` 通过（8 passed）。
- [x] 更新本计划并提交推送。

### 阶段 2：拆分 hoist 为目录模块（已完成）

- [x] 将 `src/hoist.rs` 拆为 `src/hoist/{mod,parse,merge,render}.rs`，保持现有行为不变。
- [x] 拆出测试到 `src/hoist/tests.rs`（或子模块内测试），确保全部旧测试原样通过。
- [x] 保留 `hoist::merge_versions` 的 `pub(crate)` 可用性，`manifest.rs` 无需变化。
- [x] 验收：`cargo test -p cargo-undep hoist::tests`（17 passed）、`cargo clippy -p cargo-undep --all-targets -- -D warnings` 通过。
- [x] 更新本计划并提交推送。

### 阶段 3：实现嵌套工作区同步与 path 重定位（已完成）

- [x] 新增 `src/hoist/nested.rs`：子工作区链发现、依赖读取、标准化、path 重定位、同步候选汇总。
- [x] 扩展 `HoistPlan`/`SyncedDependency`/`Group`，支持完整依赖字段（features/default-features/extras）。
- [x] 在 `plan_scoped` 中接入嵌套来源，写入父工作区 `[workspace.dependencies]`，保持幂等。
- [x] 更新文本/表格/总览输出和 `--fix` 统计。
- [x] 新增测试：
  - 子工作区 string version 同步；
  - inline table path/version/features 同步并重定位 path；
  - 多级目录和 `../` path 规范化；
  - 父工作区已有同名兼容依赖不覆盖、二次运行幂等；
  - target/dev/build 依赖表 `workspace = true` 触发同步；
  - scoped 运行同步到父工作区根；
  - CRLF 保留；
  - 文本/表格输出包含 synced。
- [x] 验收：`cargo test -p cargo-undep hoist::tests`（30 passed）、`overview_tests` 通过。
- [x] 更新本计划并提交推送。

### 阶段 4：冲突策略与错误退出（已完成）

- [x] 实现多个子工作区同 key 定义冲突时返回 `Err`，错误包含依赖名、子工作区 manifest 路径、冲突值和冲突双方使用成员。
- [x] 实现父工作区已有定义与子工作区语义化版本不兼容时返回 `Err`，兼容（含来源类型不同但版本兼容）时保留父定义。
- [x] 实现缺失来源 `MissingWorkspaceSource` skipped 报告。
- [x] 实现 `--fix` 冲突时零写入测试。
- [x] 新增测试：
  - 两个子工作区 semver 冲突报错并包含两个路径/版本；
  - 子工作区 path 冲突报错；
  - 父/子不兼容报错，父/子兼容保留父，父/子来源类型不同保留父；
  - 缺失来源 skipped；
  - 普通成员与嵌套来源冲突仍 skipped；
  - 混合显式声明与嵌套来源兼容时正确提升并改写成员。
- [x] 验收：`cargo test -p cargo-undep hoist::tests`（30 passed）、`overview_tests`（11 passed）通过。
- [x] 更新本计划并提交推送。

### 阶段 5：文档与最终验收（已完成）

- [x] 更新 `README.md`、`README-cn.md`、`DEVELOPMENT.md`，说明伪嵌套工作区 hoist 行为、synced 输出和冲突策略。
- [x] 用临时 fixture 模拟 axescan（`exclude = ["deps"]` + 子工作区独立依赖）做端到端 `hoist` / `--fix` 验证：预览列出 synced，`--fix` 仅更新父根 manifest 并重定位 path，子工作区 manifest 未变，二次运行幂等。真实 `E:\workspace\axescan` 当前因父/子 `zstd` 版本要求 `0.14` vs `0.13.3` 语义化冲突按设计报错退出。
- [x] 最终验收：`cargo fmt -p cargo-undep -- --check`、`cargo clippy -p cargo-undep --all-targets -- -D warnings`、`cargo test -p cargo-undep`（173 passed，使用隔离 TEMP 避免宿主 `~/.cargo/config.toml` 镜像干扰既有 registry 测试）、`RUSTDOCFLAGS='-D warnings' cargo doc -p cargo-undep --no-deps` 全部通过。
- [x] 更新本计划并提交推送。

## 风险与约束

- 不对子工作区 manifest 做任何写操作，submodule 内部保持干净。
- 冲突必须在 plan 阶段返回错误，保证 `--fix` 不会产生部分写入。
- 现有非嵌套工作区 hoist 行为保持不变。
- 路径比较使用绝对词法规范化路径，避免 Windows 分隔符和 `./` 导致误判。
