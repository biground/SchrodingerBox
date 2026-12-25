# R-207 Round 1 独立代码审查任务书

- 工单：`207` — Wave 2A 对话流、流式性能、坐标与分页、链接、看门狗/监听提示（`features/transcript/**`）
- 目标 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__207-feature-transcript`
- 分支：`wo/207-feature-transcript`
- 被审精确 HEAD SHA：`57874af2fef5a3cbaaaa5ac767ab36a884651d1b`
- 基线 SHA：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- Diff 补丁：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\207\REVIEW_DIFF_R1.patch`
- 需求与派工书：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\207\DISPATCH.md`
- 审查报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\207\REVIEW_R1.md`

## S 串行核验事实（禁止审查员运行 `cargo` / `rustc`）
- `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..57874af2fef5a3cbaaaa5ac767ab36a884651d1b` 严格限定在 `crates/app-nsh/src/features/transcript/**`（10 文件，0 触碰 42 份冻结父文件）：
```
A	crates/app-nsh/src/features/transcript/coords.rs
A	crates/app-nsh/src/features/transcript/empty_state.rs
A	crates/app-nsh/src/features/transcript/links.rs
M	crates/app-nsh/src/features/transcript/mod.rs
A	crates/app-nsh/src/features/transcript/pagination.rs
A	crates/app-nsh/src/features/transcript/row.rs
A	crates/app-nsh/src/features/transcript/stream.rs
A	crates/app-nsh/src/features/transcript/tests.rs
A	crates/app-nsh/src/features/transcript/watch_notice.rs
A	crates/app-nsh/src/features/transcript/watchdog.rs
```
- Diff 统计：
```
 crates/app-nsh/src/features/transcript/coords.rs   | 1037 ++++++++
 .../app-nsh/src/features/transcript/empty_state.rs |  339 +++
 crates/app-nsh/src/features/transcript/links.rs    |  260 ++
 crates/app-nsh/src/features/transcript/mod.rs      |   87 +-
 .../app-nsh/src/features/transcript/pagination.rs  |  506 ++++
 crates/app-nsh/src/features/transcript/row.rs      | 2539 ++++++++++++++++++++
 crates/app-nsh/src/features/transcript/stream.rs   | 1979 +++++++++++++++
 crates/app-nsh/src/features/transcript/tests.rs    | 1712 +++++++++++++
 .../src/features/transcript/watch_notice.rs        |  935 +++++++
 crates/app-nsh/src/features/transcript/watchdog.rs |  896 +++++++
 10 files changed, 10251 insertions(+), 39 deletions(-)
```
- `rustfmt --edition 2024 --check` 覆盖全部 10 个文件：`exit=0`
- `cargo check -p workbench-app-nsh --bins --tests --locked`：`exit=0`，`workbench-app-nsh` **0 warnings**
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked`：**3/3 全通过（121 passed; 0 failed）**

## 审查红线与重点核查项
1. 核对 `.workorders/207/DISPATCH.md` 及 GPUI 参考基线：
   - **流式 O(1) 行槽增量更新与防驱逐**：`RowSlot` 仅按行键更新，严禁订阅 `sidebar_rev`/`workspace_rev`，严禁整表重挂；正在流式输出的行受保护不被驱逐并在结束/切走/归档时释放；
   - **分页与锚点稳定**：向前 prepend 历史页保持滚动锚点与展开的 `TurnProcess` 键迁移；后台隐藏结算通知过滤；
   - **坐标映射 `coords.rs`（供 `210` 消费）**：单换行与多空行（`&nbsp;`）保留、双向 UTF-16/UTF-8 偏移映射无 panic、边界安全；
   - **思考/执行过程折叠与工具卡委派**：生成最终回复时自动折叠本 turn 过程、保持未决审批/提问卡展开；通过 `CardRenderPort` / `MessageExtrasPort` 正确透传显式 `CardTargetContext` 与上下文；
   - **链接 / 看门狗（Scheme C）/ Watch 通知（Scheme A）/ 空态 / 用户消息编辑守卫**：严禁在用户气泡出现“从此分叉”；严禁 `< 15px` UI 字体；无生产 `unwrap()`/`expect()`；无无限重试/重入借用；
   - `features/transcript/tests.rs` 真实覆盖上述不变量。
2. **期外豁免与规模边界**：
   - `207` 严格禁止修改 42 份冻结父文件，不要因未修改冻结父文件或下游 `210` 尚未合入给 `request_changes`；仅 P0/P1 实质缺陷判 `request_changes`，低频建议归 P2 判 `approve_with_notes`。

## 输出要求
1. 只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`；
2. 审查报告完整写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\207\REVIEW_R1.md`；
3. 首行及最终回复首行必须严格包含机读裁决行：
   `REVIEW 207 57874af2fef5a3cbaaaa5ac767ab36a884651d1b approve | approve_with_notes | request_changes`
