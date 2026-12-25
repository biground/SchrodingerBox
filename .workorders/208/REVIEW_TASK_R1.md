# R-208 Round 1 独立代码审查任务书

- 工单：`208` — Wave 2A 底部输入区、五浮层、斜杠命令、@ 引用、排队/Steer、Ghost 预测、附件拖拽与发前预检（`features/composer/**`）
- 目标 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__208-feature-composer`
- 分支：`wo/208-feature-composer`
- 被审精确 HEAD SHA：`b7e6513724d6f3b650c116eeae6452ef720e5f8b`
- 基线 SHA：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- Diff 补丁：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\208\REVIEW_DIFF_R1.patch`
- 需求与派工书：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\208\DISPATCH.md`
- 审查报告落盘路径：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\208\REVIEW_R1.md`

## S 串行核验事实（禁止审查员运行 `cargo` / `rustc`）
- `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..b7e6513724d6f3b650c116eeae6452ef720e5f8b` 严格限定在 `crates/app-nsh/src/features/composer/**`（12 文件，0 触碰 42 份冻结父文件）：
```
A	crates/app-nsh/src/features/composer/attachments.rs
A	crates/app-nsh/src/features/composer/dock.rs
A	crates/app-nsh/src/features/composer/mention.rs
M	crates/app-nsh/src/features/composer/mod.rs
A	crates/app-nsh/src/features/composer/popovers.rs
A	crates/app-nsh/src/features/composer/prediction.rs
A	crates/app-nsh/src/features/composer/preflight.rs
A	crates/app-nsh/src/features/composer/queue.rs
A	crates/app-nsh/src/features/composer/slash.rs
A	crates/app-nsh/src/features/composer/state.rs
A	crates/app-nsh/src/features/composer/tests.rs
A	crates/app-nsh/src/features/composer/usage_bar.rs
```
- Diff 统计：
```
 .../app-nsh/src/features/composer/attachments.rs   |  996 ++++++++++
 crates/app-nsh/src/features/composer/dock.rs       | 2029 ++++++++++++++++++++
 crates/app-nsh/src/features/composer/mention.rs    |  665 +++++++
 crates/app-nsh/src/features/composer/mod.rs        |  298 ++-
 crates/app-nsh/src/features/composer/popovers.rs   |  885 +++++++++
 crates/app-nsh/src/features/composer/prediction.rs |  912 +++++++++
 crates/app-nsh/src/features/composer/preflight.rs  |  488 +++++
 crates/app-nsh/src/features/composer/queue.rs      |  485 +++++
 crates/app-nsh/src/features/composer/slash.rs      | 1628 ++++++++++++++++
 crates/app-nsh/src/features/composer/state.rs      |  413 ++++
 crates/app-nsh/src/features/composer/tests.rs      | 1670 ++++++++++++++++
 crates/app-nsh/src/features/composer/usage_bar.rs  | 1204 ++++++++++++
 12 files changed, 11646 insertions(+), 27 deletions(-)
```
- `rustfmt --edition 2024 --check` 覆盖全部 12 个文件：`exit=0`
- `cargo check -p workbench-app-nsh --bins --tests --locked`：`exit=0`，`workbench-app-nsh` **0 warnings**
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked`：**3/3 全通过（122 passed; 0 failed）**

## 审查红线与重点核查项
1. 核对 `.workorders/208/DISPATCH.md` 及 GPUI 参考基线（`crates/app/src/composer/**`、`crates/app/src/layout/compose.rs` 等）：
   - **五浮层互斥与视口钳制**：模型/思考档位/Agy 权限模式/斜杠命令/`@` 引用浮层互斥、超框滚动与视口夹紧，底部简约图标按钮；
   - **斜杠 `/` 与 `@` 引用**：Skill 与模板加载、3 字段模板校验、Chip 剥离（含 `strip_slash_trigger_for_chip`）、IME 组合输入直通、模糊筛选；
   - **排队模式与 Steer**：任务执行中排队/编辑/删除/手动 Steer/按会话状态自动出队（仅出队完成的 A，不动运行中的 B 或停止的 C）、关闭密封、`install` 拦截队列意图不回落直发；
   - **发前预检 `preflight.rs`**：无批注直发、有批注且审查员缺失 fail-closed 保草稿、`NeedPage`/`Loading` 双桩绝不发、收到 Notice 后单次重验、草稿版本漂移中止、`StaleLocked` 锁存；
   - **Ghost 预测**：候选切换（`Alt+[/]` / 箭头）、IME 与浮层门禁、CJK/Emoji 多行包裹截断且接受不带省略号、未 present 回执不抢 Tab；
   - **附件与拖拽**：本地/远端隔离（远端拒本地文件拖拽）、`DraggedThreadRef` 去重保留正文、`file://` 拒 `thread://`；
   - **远端创建核验与 `usage_bar.rs`（供 `215` 消费）**：区分 finish-waiting 与显式 acknowledge；`estimate_quota` 与本地重置时间格式化；
   - **红线**：严禁 `< 15px` UI 字体、严禁读取活动指针代替显式 target、严禁生产 `unwrap()`/`expect()`、零原始 token 行订阅、`RefCell` 无重入借用；
   - `features/composer/tests.rs` 真实覆盖上述行为。
2. **期外豁免与规模边界**：
   - `208` 严格禁止修改 42 份冻结父文件，不要因未改冻结父文件或下游 `215` 尚未合入给 `request_changes`；仅 P0/P1 实质缺陷判 `request_changes`，其余归 P2 判 `approve_with_notes`。

## 输出要求
1. 只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`；
2. 审查报告完整写入 `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\208\REVIEW_R1.md`；
3. 首行及最终回复首行必须严格包含机读裁决行：
   `REVIEW 208 b7e6513724d6f3b650c116eeae6452ef720e5f8b approve | approve_with_notes | request_changes`
