# R-209 独立代码审查任务（Round 1）

## 1. 审查对象与基线
- **工单**：`209` — Wave 2A 交互式卡片与工具聚合工厂（`features/cards/**`）
- **Worktree 路径**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__209-feature-cards`
- **分支**：`wo/209-feature-cards`
- **冻结基线 SHA**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **被审提交 SHA**：`472ea9caad0f6f90c084531df1c76b75522ad067`
- **完整 Diff 文件**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\209\REVIEW_DIFF_R1.patch`
- **派工书与上游对照基准**：
  - `D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\209\DISPATCH.md`
  - `D:\WorkSpace\Everything\gpui-harness-workbench\crates\app\src\cards\mod.rs`（GPUI 1:1 业务对照基准）

## 2. 主监督 S 已完成的串行编译测试事实
- `git diff --name-status 209552c5..472ea9ca` 仅包含 `crates/app-nsh/src/features/cards/**` 下 8 个文件（`mod.rs`, `approval.rs`, `question.rs`, `diff.rs`, `plan.rs`, `tool_group.rs`, `humor.rs`, `tests.rs`），42 份冻结父文件零改动；
- `rustfmt --edition 2024 --check` 全部 8 文件退出码 `0`；
- `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`（`workbench-app-nsh` 0 告警）；
- 连续 3 次多线程 `cargo test -p workbench-app-nsh --locked` 全部 `113 passed; 0 failed`（较冻结基线 103 净增 10 组卡片单测）。

## 3. 重点对抗性审查维度（对照 95%–97% 1:1 还原度与红线）
1. **严格使用 `CardTargetContext`（F5 / R2 §四 / R4 §4 红线）**：
   - `approval.rs` 与 `question.rs` 提交 `UiIntent::ResolveApproval` / `UiIntent::SubmitQuestion` 时是否 100% 使用传入的 `target.{host_id, shared_workspace_id, thread_id}` 与卡片自身 `interaction_id`？是否存在任何读取 `active_thread_id` / `active_remote_thread` / `latest_selection` 猜测来源的漏口？
   - 审批与问答提交中态防双击重复提交是否按 `(host_id, shared_workspace_id, thread_id, interaction_id)` 隔离？收到 `InteractionResolved`/`RemoteInteractionResolved` 是否立即锁定终态禁止重发？收到作用域匹配的 `CoreEvent::Error` 是否恢复可重试且**绝不**因恢复/重挂载/切换会话自动重放？
   - **特别核查 `install(cx)` 观察器**：错误恢复匹配条件是否精准（不会因为别的会话/别的操作报错而误把正在等待回执的审批/问答退回可重试导致重复提交！）？
2. **15px 最小字号铁律 & SVG 显式着色 & Toast 复用**：
   - 核查所有 UI 卡片标题、选项、按钮、摘要文字是否 `>= 15.0px`，Diff/代码行是否 `>= 13.0px`；
   - 核查所有内联 SVG 图标是否显式 `.text_color(...)`；
   - 核查是否严格复用 `cx.store.toast`（`ToastController`），未另挂全局 Toast 层。
3. **1:1 业务功能完整性（对照 `crates/app/src/cards/mod.rs`）**：
   - 审批卡：`approval_target_supports_session_allow` 规则、`session_approval_submission_note` 编码、批准/会话允许/拒绝/备注、Diff 预览；
   - 问答卡：单问单选/多选/自由文本、多问分项 `Vec<QuestionPromptAnswer>` 与取消；
   - Myers 多 Hunk Diff 引擎与 `plan_diff_render_lines` 大 Diff 行折叠保护（默认 400 行、展开/收起、复制）；
   - 执行计划卡 `AgyPlanSnapshot` 分段进度条与可展开步骤清单；
   - 工具调用行与相邻工具组聚合 `ToolGroupKind`/`ToolGroupAggregateStatus`/`summarize_tool_call_group`、回合过程摘要 `TurnProcessSummary` 与 174 条趣味文案池 `pick_humor_quip`。
4. **单次挂载响应性与性能**：
   - 确认卡片与 `CardDomainStore` 无无界内存泄漏风险、无 per-token 全量重排问题。

## 4. 审查输出要求
- **只读审查，严禁修改任何业务源码，严禁运行 `cargo` / `rustc`**；
- 将完整审查报告写入：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\209\REVIEW_R1.md`；
- 报告开头必须明确给出 `Verdict: approve` / `approve_with_notes` / `request_changes`，并按 `P0` / `P1` / `P2` 附精确文件行号证据。
