# 派工任务书：`209` — Wave 2A 交互式卡片与工具聚合工厂全量 1:1 迁移（`features/cards/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/209-feature-cards`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/cards/**`（子模块如 `approval.rs`, `question.rs`, `diff.rs`, `plan.rs`, `tool_group.rs`, `humor.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件（见 `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json`）、`features/mod.rs`、`contracts/**`、`shell/**`、`store/**`、`bridge/**`、`theme/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock` 或任何其他域文件！若发现缺失共享能力，立刻停手回报主监督 `S`，绝不越界改父文件。
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 检查本域 `.rs` 文件与 `git status`/`git diff`/`git commit`。
  2. **15px 最小字号铁律**：所有卡片标题、选项、按钮、摘要文字 `>= px(15.)`，Diff 代码行 `>= px(13.)`。
  3. **严格使用 `CardTargetContext`（F5 / R2 §四 必验）**：
     - 实现 `CardRenderPort::{render_interaction_card(&self, cx, target: &CardTargetContext, card), render_transcript_card(&self, cx, target: &CardTargetContext, item)}`；
     - 提交 `UiIntent::ResolveApproval` / `UiIntent::SubmitQuestion` 时**必须**使用传入的 `target.{host_id, shared_workspace_id, thread_id}` 与卡片自身 `interaction_id`（**严禁**读 `active_thread_id` 或从当前活动会话猜测来源！确保查看 B 时批准 A、跨主机同名 `thread_id` 精准投递！）；
     - 提交中防重复点击：按 `(target, interaction_id)` 维护本地提交中态，**已受理待回执绝不重发**，收到回执进入终态，收到失败/拒收错误后恢复可重试；
     - 复用 `204` 的全局 `cx.store.toast`（`ToastController`）做告警去重提示，**绝不**另挂全局 Toast 层。
  4. **先读共享契约**：写代码前必读 `crates/app-nsh/src/contracts/{intent,ports}.rs` 与 `store/mod.rs`，确认 `CardTargetContext`、`ResolveApproval`、`SubmitQuestion` 与 `InteractionCard` 签名。
- **1:1 对照参考基线**：
  - `crates/app/src/cards/mod.rs`（5,304 LOC 完整业务逻辑：审批卡含会话级放行、单问/多问交互卡含自由输入与取消、Myers 多 Hunk Diff 与大 Diff 行折叠保护 `plan_diff_render_lines`、计划卡、工具调用行与相邻工具组聚合 `ToolGroupKind`/`ToolGroupAggregateStatus`/`summarize_tool_call_group`、回合过程摘要 `TurnProcessSummary` 与 174 条趣味文案池 `pick_humor_quip`/`HumorCopyPool`）

## 必达功能清单（目标还原度 95%–97%）
1. **审批卡片 (`approval.rs`)**：
   - 展示审批命令/文件/风险摘要、批准 / 拒绝 / 会话级允许（遵循 `approval_target_supports_session_allow` 与 `session_approval_submission_note` 精确规则）、可选审批备注输入；
   - 区分待处理 / 提交中（已受理待回执防双击重复提交）/ 错误可重试 / 已批准 / 已拒绝 / 已取消态，已解决卡片按钮立即禁用并呈现终态徽标。
2. **结构化问答卡片 (`question.rs`)**：
   - 支持单问单选/多选 + 自定义自由文本输入，以及多问顺序/分项作答（`Vec<QuestionPromptAnswer>`）与取消；
   - 提交走 `UiIntent::SubmitQuestion` 并携带精确 `target` 身份，防重复提交，错误可恢复。
3. **真实 Myers 多 Hunk Diff 卡片 (`diff.rs`)**：
   - 完整移植 `crates/app/src/cards/mod.rs` 的 Myers 多 Hunk Diff 计算与渲染（解决伪全量 Diff，WO-011）；
   - 实现大 Diff 渲染行折叠保护（`plan_diff_render_lines(max_lines)`），支持「展开全部 / 收起」、增删行号与高对比度底色、单次点击复制。
4. **执行计划卡片 (`plan.rs`)**：
   - 展示结构化计划步骤、完成/进行中/待办进度条与展开详情，与 `207` 对话流及 `208` 输入坞计划条风格一致。
5. **相邻工具调用合并卡 & 回合过程摘要 (`tool_group.rs`, `humor.rs`)**：
   - 完整移植 `ToolGroupKind`、`ToolGroupAggregateStatus`、`summarize_tool_call_group` 与展开/折叠新样式（WO-005）；
   - 完整移植 `TurnProcessSummary` / `summarize_turn_process` 与全部 **174 条趣味文案池**（受 `store.preferences.get().humorous_process_copy` 开关控制，开启时按稳定种子选取趣味文案，关闭时展示克制技术摘要）；
   - 导出干净的聚合纯函数供 `207` 经 `CardRenderPort` 调用或复用，保持卡片极简无重壳嵌套、SVG 图标按主题着色、可聚焦行不重复绑定 `on_key_down`。
6. **单元测试（`features/cards/tests.rs`）**：
   - 覆盖：查看 B 时批准 A 的 `CardTargetContext` 精确目标归属、跨 host 同名 `thread_id` 隔离、重复点击仅提交一次（已受理待回执不重发）与拒收/失败后可恢复重试；
   - 覆盖会话级放行判定规则、多问 `QuestionSubmission` 组装与取消、计划卡渲染；
   - 覆盖 Myers 多 Hunk Diff 正确性与大 Diff `plan_diff_render_lines` 折叠；
   - 覆盖工具组聚合统计、174 条趣味文案开关（确定性选取 + 关闭降级）、仅复用全局 Toast 层与本域源码零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/cards/**/*.rs` 确认 `exit=0`；
- 确认 `git status --short` 100% 落在 `crates/app-nsh/src/features/cards/**`（严禁运行 cargo）；
- 提交干净 commit 至 `wo/209-feature-cards` 并回报精确 HEAD SHA 与改动摘要。

## Stage 1 终审交接补充约束（AUDIT_REPORT_R4 §4 / R5 §3 / R7）
- 冻结基线已更新至 eat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9（42 文件三口径 SHA256 以 .workorders/F-Stage1/FROZEN_BASELINE_SHA256.json 为准）。
- 所有审批、问答操作严格以 CardTargetContext 传入的卡片所属 (host_id, shared_workspace_id, thread_id) 派发，绝不猜测或读取 ctive_thread_id。
- 审批与问答严格遵守写队列与一次性回执语义，**严禁**因恢复、重挂载或切换会话而自动重放；复用 cx.store.toast 做告警去重。
