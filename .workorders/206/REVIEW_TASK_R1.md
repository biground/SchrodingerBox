# R-206 Round 1 独立代码审查任务书

- 工单：`206` — Wave 2A 侧栏全量迁入（`features/sidebar/**`）
- 目标 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__206-feature-sidebar`
- 分支：`wo/206-feature-sidebar`
- 被审精确 HEAD SHA：`0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26`
- 基线 SHA：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- Diff 补丁：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\206\REVIEW_DIFF_R1.patch`
- 需求与派工书：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\206\DISPATCH.md`
- 审查报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\206\REVIEW_R1.md`

## S 串行核验事实（禁止审查员运行 `cargo` / `rustc`）
- `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26` 严格限定在 `crates/app-nsh/src/features/sidebar/**`（9 文件，0 触碰 42 份冻结父文件）：
```
A	crates/app-nsh/src/features/sidebar/menus.rs
M	crates/app-nsh/src/features/sidebar/mod.rs
A	crates/app-nsh/src/features/sidebar/modals.rs
A	crates/app-nsh/src/features/sidebar/narrow_drawer.rs
A	crates/app-nsh/src/features/sidebar/needs_you.rs
A	crates/app-nsh/src/features/sidebar/peer_panel.rs
A	crates/app-nsh/src/features/sidebar/state.rs
A	crates/app-nsh/src/features/sidebar/tests.rs
A	crates/app-nsh/src/features/sidebar/tree.rs
```
- Diff 统计：
```
 crates/app-nsh/src/features/sidebar/menus.rs       |  632 ++++
 crates/app-nsh/src/features/sidebar/mod.rs         |  657 +++-
 crates/app-nsh/src/features/sidebar/modals.rs      |  368 +++
 .../app-nsh/src/features/sidebar/narrow_drawer.rs  |  303 ++
 crates/app-nsh/src/features/sidebar/needs_you.rs   |  847 +++++
 crates/app-nsh/src/features/sidebar/peer_panel.rs  | 1013 ++++++
 crates/app-nsh/src/features/sidebar/state.rs       |  567 ++++
 crates/app-nsh/src/features/sidebar/tests.rs       | 1032 ++++++
 crates/app-nsh/src/features/sidebar/tree.rs        | 3430 ++++++++++++++++++++
 9 files changed, 8821 insertions(+), 28 deletions(-)
```
- `rustfmt --edition 2024 --check` 覆盖全部 9 个文件：`exit=0`
- `cargo check -p workbench-app-nsh --bins --tests --locked`：`exit=0`，`workbench-app-nsh` **0 warnings**
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked`：**3/3 全通过（112 passed; 0 failed）**

## 审查红线与重点核查项
1. 核对 `.workorders/206/DISPATCH.md` 及 GPUI 参考基线（`crates/app/src/sidebar/**`）中的全部功能与交互闭环：
   - AC-1 侧栏多层级代理委派树（父/子/孙/曾孙折叠展开、运行态图标/动画、NeedsYou 置顶卡片、Peer 面板、重命名/级联归档确认弹窗、右键菜单、Workspace 目录树与折叠）；
   - 窄屏抽屉（`narrow_drawer.rs`）：640 / 759 DIP 覆盖层可达性、点击外部/切换线程自动关闭；
   - 严禁读取活动指针代替显式 target 参数（跨 host/workspace/thread 隔离）；
   - 全局字号红线：严禁 `< 15px` 字体、严禁 `caption_size`/`ui_sm_size` 绕过；
   - SVG/图标与 Toast 统一通道；
   - 状态机/信号生命周期、无内存泄漏/无界增长、无 `unwrap()`/`expect()` 生产恐慌；
   - `features/sidebar/tests.rs` 真实覆盖上述行为，非空壳假测试。
2. **期外豁免与规模边界**：
   - `206` 严格禁止修改 42 份冻结父文件（如 `main.rs`/`shell.rs`/`bridge/mod.rs` 集成连线由 Wave 2A 后的主框架/Stage 3 统一挂接，或按现有 `SidebarPort` 约定对接）；不要因“未修改冻结父文件”给 `request_changes`。
   - 仅当存在 P0/P1 实质缺陷（逻辑错漏、崩溃/panic 风险、跨 host/workspace 串扰、核心功能缺失、静默吞错、字号/白名单红线违规）时判 `request_changes`；低频边角与后续集成建议归 `P2` 并判 `approve_with_notes`。

## 输出要求
1. 只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`；
2. 审查报告完整写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\206\REVIEW_R1.md`；
3. 首行及最终回复首行必须严格包含机读裁决行：
   `REVIEW 206 0dbfa9fd11e9f7899fbca2b9c39e8b652a304f26 approve | approve_with_notes | request_changes`
