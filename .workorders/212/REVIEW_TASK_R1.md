# R-212 Round 1 独立代码审查任务书

- 工单：`212` — Wave 2B 辅助区（BTW 独立旁路提问窗口/面板 + Scratchpad 划词暂存篮，`features/auxiliary/**`）
- 目标 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__212-feature-auxiliary`
- 分支：`wo/212-feature-auxiliary`
- 被审精确 HEAD SHA：`b5febd5a1414fef349fba45f2588748158c54fa0`
- 基线 SHA：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- Diff 补丁：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\212\REVIEW_DIFF_R1.patch`
- 需求与派工书：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\212\DISPATCH.md`
- 审查报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\212\REVIEW_R1.md`

## S 串行核验事实（禁止审查员运行 `cargo` / `rustc`）
- `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..b5febd5a1414fef349fba45f2588748158c54fa0` 严格限定在 `crates/app-nsh/src/features/auxiliary/**`（4 文件，0 触碰 42 份冻结父文件）：
```
A	crates/app-nsh/src/features/auxiliary/btw.rs
M	crates/app-nsh/src/features/auxiliary/mod.rs
A	crates/app-nsh/src/features/auxiliary/scratchpad.rs
A	crates/app-nsh/src/features/auxiliary/tests.rs
```
- Diff 统计：
```
 crates/app-nsh/src/features/auxiliary/btw.rs       | 2895 ++++++++++++++++++
 crates/app-nsh/src/features/auxiliary/mod.rs       |  515 +++-
 .../app-nsh/src/features/auxiliary/scratchpad.rs   | 3095 ++++++++++++++++++++
 crates/app-nsh/src/features/auxiliary/tests.rs     | 1061 +++++++
 4 files changed, 7523 insertions(+), 43 deletions(-)
```
- `rustfmt --edition 2024 --check` 覆盖全部 4 个文件：`exit=0`
- `cargo check -p workbench-app-nsh --bins --tests --locked`：`exit=0`，`workbench-app-nsh` **0 warnings**
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked`：**3/3 全通过（113 passed; 0 failed）**

## 审查红线与重点核查项
1. 核对 `.workorders/212/DISPATCH.md` 及 GPUI 参考基线（`crates/app/src/btw*`、`scratchpad*` 等）：
   - BTW 旁路提问：会话隔离、草稿按 `(host, workspace, thread)` 精确隔离、发送/流式回复/关闭/清除状态机与防并发竞态；
   - Scratchpad 划词暂存篮：增删改排、批量导出/送入新会话 Markdown 格式（兼容 `/nlm`）、有界容量与持久/清理语义；
   - 严禁读取活动指针代替显式 target 参数、严禁 `< 15px` 字号、严禁生产路径 `unwrap()`/`expect()`、无无界内存泄漏；
   - `features/auxiliary/tests.rs` 真实覆盖上述行为。
2. **期外豁免与规模边界**：
   - `212` 严格禁止修改 42 份冻结父文件，不要因未改冻结父文件给 `request_changes`；仅 P0/P1 实质缺陷判 `request_changes`，其余归 P2 判 `approve_with_notes`。

## 输出要求
1. 只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`；
2. 审查报告完整写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\212\REVIEW_R1.md`；
3. 首行及最终回复首行必须严格包含机读裁决行：
   `REVIEW 212 b5febd5a1414fef349fba45f2588748158c54fa0 approve | approve_with_notes | request_changes`
