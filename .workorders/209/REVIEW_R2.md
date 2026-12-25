# WO-209 Round 2 增量复审报告

**Verdict: `approve_with_notes`**

- 工单：`209` — Wave 2A 交互式卡片与工具聚合工厂（`features/cards/**`）
- 审查人：R-209（Round 2）
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__209-feature-cards`
- 分支 / HEAD：`wo/209-feature-cards` @ `95c55c60764ff6c2dad3e46a07385346e22a8275`（已核对，前序提交 `472ea9ca`）
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 增量补丁：`.workorders/209/REVIEW_DIFF_R2_INCR.patch`（1,106 行，改动 `approval.rs` / `mod.rs` / `tests.rs` / `tool_group.rs` 4 文件）；已对照 worktree 最新源码逐行核查。
- 合规声明：只读审查；未修改任何业务源码；未运行 `cargo` / `rustc`。S 提供的 `git diff --name-status`、`rustfmt --check`、`cargo check`、3 次 `cargo test (118 passed; 0 failed)` 作为事实引用。
- 复审结论：R1 的 **P1-1** 以及 **P2-1 / P2-2 / P2-3 / P2-4 / P2-10** 均已在白名单内按约定方向修复，并有新增 5 组回归测试（`tests.rs:926-1547`）；未发现新的 P0/P1 阻断问题。存在若干非阻断的残余边界/测试强度/接口一致性备注（见 §3），故给 `approve_with_notes`。

---

## 1. R1 问题闭环核验

### 1.1 P1-1 `CoreEvent::Error` 严格 fail-closed 作用域匹配 —— 已修复，通过

**位置：** `crates/app-nsh/src/features/cards/mod.rs:680-749`

- 本地分派（`mod.rs:695-712`）：`ResolveApproval` / `ResolveApprovalForSession` 仅收集 `host_id.is_none() && kind == Approval && Submitting` 的候选；`ResolveQuestion` / `ResolveMultiQuestion` / `CancelQuestion` 仅收集本地 `Question` 候选。最终仅当 `candidates.len() == 1` 时才把唯一候选置 `Failed(message)` 并弹全局去重 Toast（`mod.rs:732-747`），不再批量解锁无关线程/卡片。
- 远程分派（`mod.rs:713-728`）：`ResolveRemoteInteraction` 必须解析出非空 `(err_host, err_tid)`，否则 `return 0`（`mod.rs:714-719`，严格 fail-closed，原 `None => true` 已移除）；随后只收集 `Submitting && host == err_host && thread == err_tid` 的唯一候选，多于一个同样 fail-closed（`mod.rs:720-727, 732-737`）。
- 观察器仍仅响应事件、不派发任何 intent（`mod.rs:1037-1066`），无自动重放。
- 新回归测试：
  - `p1_1_local_error_is_fail_closed_under_concurrent_submitting_and_unlocks_when_unique`（`tests.rs:926-996`）：覆盖双并发本地审批同时 `Submitting` 时不误解锁、拒绝重复点击、另一张结算后唯一候选恢复 `Failed` 并可重试；
  - `p1_1_remote_error_fail_closed_on_missing_target_multi_interaction_and_multi_workspace`（`tests.rs:997-1093`）：覆盖无 target 参数零解锁、同 `(host, thread)` 多交互 fail-closed、跨 `shared_workspace_id` 歧义 fail-closed、按 workspace 精确结算与备注隔离（`mod.rs:596-619, 644-655`）。
- 与核心事件生产端核对一致：本地 `Resolve*` 错误仍仅带裸 `operation`（`crates/core/src/command/dispatch.rs:400`），远程错误固定 `ResolveRemoteInteraction({host}/{tid})`（`crates/core/src/command/remote_views.rs:602,1097`），当前 fail-closed 策略是 209 白名单内可实现的最安全方案。

### 1.2 P2-1 未知 harness 时会话级放行 fail-closed 隐藏 —— 已修复，通过

- `resolve_target_harness` 返回 `Option<HarnessKind>`（`mod.rs:946-990`）：远端优先按 `host + shared_workspace_id + thread_id` 精确匹配 `remote_host_states`，其次匹配 `pinned_remote_thread_cache`（workspace 一致性校验，`mod.rs:967-976`），无法命中返回 `None`（`mod.rs:977`）；本地回退亦返回 `Option`（`mod.rs:979-989`），不再伪造 Codex。
- 新增门禁 `should_show_session_allow_button(Option<HarnessKind>, ApprovalTargetKind)`（`approval.rs:44-51`），`render_approval_body` 已改为接收 `Option<HarnessKind>` 并接入（`approval.rs:164-188`）。
- 测试 `p2_1_unknown_remote_harness_fails_closed_and_hides_session_allow`（`tests.rs:1094-1135`）覆盖已知 Codex/Agy 与未知远端三类。

### 1.3 P2-2 审批 Diff 展开键补全 host/workspace 隔离 —— 已修复，通过

- 新增 `approval_diff_expand_key`（`approval.rs:53-61`），键为 `approval-diff:{host|local}:{workspace}:{thread}:{card_id}:{ix}`；`render_approval_body` 已改用该 helper（`approval.rs:208`）。
- 测试断言跨 workspace / 跨 host 键不同（`tests.rs` 中 `p1_1_remote_error...` 尾部，约 `tests.rs:1083-1092`）。

### 1.4 P2-3 `settle_interaction` 全四元组匹配 —— 已修复，通过

- `settle_interaction` 增加 `shared_workspace_id: Option<&str>` 参数（`mod.rs:576-583`），submissions 匹配逻辑（`mod.rs:587-627`）与 notes/drafts 清理（`mod.rs:632-655`）均按 host + workspace + thread + interaction 处理；workspace 缺失时有明确保守规则（本地严格要求 `None`；远端 `None` 时优先 `None` 键，否则仅在唯一 base match 时结算，多 workspace 歧义 fail-closed，`mod.rs:596-619`）。
- `install` 本地事件传 `(None, None, tid, iid)`（`mod.rs:1045`）；远端事件通过 `resolve_unique_remote_workspace_id`（`mod.rs:992-1016`，仅查 `remote_host_states` 与 `pinned_remote_thread_cache`，不读活动指针）解析唯一 workspace 后传入（`mod.rs:1052-1059`）。
- 测试覆盖按 workspace 精确结算且只清理对应备注（`tests.rs:1015-1082`）。

### 1.5 P2-4 `CardDomainStore` 有界缓存/墓碑 —— 已修复，通过

- 新增 `MAX_CARD_SUBMISSION_RECORDS = 512`、`MAX_CARD_UI_CACHE_ENTRIES = 1024`（`mod.rs:451-456`）与 FIFO 顺序队列字段（`mod.rs:460-472`）。
- `prune_submissions_if_needed`（`mod.rs:496-513`）只淘汰最早的非 `Submitting` 墓碑，在途提交锁不会被驱逐；`begin_submission`（`mod.rs:540-568`）、`settle_interaction`（`mod.rs:628-630`）接入清理；`diff_full_expanded` / `tool_expanded` / `tool_output_budgets`（`mod.rs:820-906`）均按 FIFO 截断且移除/淘汰时维护队列一致性。
- 测试 `p2_4_card_domain_store_caps_tombstones_and_ui_caches_without_evicting_submitting`（`tests.rs:1136-1175`）验证墓碑上限、在途锁保留、三类 UI 缓存上限。

### 1.6 P2-10 工具组卡响应式子工具展开 —— 已修复（附残余备注）

- `render_tool_call_group_card`（`tool_group.rs:1443-1479`）已改为返回 `dynamic` 闭包，内部读取 `domain.rev` 与 `theme_mode`，调用内层 `render_tool_call_group_card_inner`（`tool_group.rs:1482` 起），点击子工具行触发 `toggle_tool_expanded` 后会刷新。
- 备注见 §3-3/§3-4：wrapper 忽略了传入的 `_theme`、克隆整份 `records`，且新增直接渲染测试未真正执行该 dynamic 闭包。

### 1.7 P2-6 直接渲染单测加固与静态字号守卫 —— 部分改进，附残余备注

- 新增 `direct_render_approval_and_question_bodies_and_tool_group_without_lazy_noop`（`tests.rs:1176-1547`）：直接调用 `render_approval_body`（Codex / None harness / resolved）、`render_question_body`（单问 + 多问）、`render_tool_call_card`、`render_tool_call_group_card`（collapsed/expanded）；审批/问答/单工具卡路径已真正执行（不再依赖懒 `dynamic`）。
- 字号静态守卫升级（`tests.rs:893-911`）：扫描所有 `.text_size(` 参数并拒绝 `caption_size` / `ui_sm_size`，保留 `< 15.0` 字面量拒绝；不过所有生产代码仍走 `px(ui_px)` / `px(code_px)`，该守卫对“自定义任意变量名”仍非完备（当前代码经人工 grep 仍全部合规）。
- 残余缺口见 §3-4（组卡 dynamic 闭包、注释所称 submitting 状态未实际构造等）。

### 1.8 P2-7 文案数量口径 —— 已由 S 裁决

- 确认以权威基线 `crates/app/src/cards/mod.rs` 实测 **159 条唯一趣味文案**为 1:1 验收口径；原派工书 174 属历史文档笔误；当前 `humor.rs` 与基线 7 池逐字符串一致，无需改动。

---

## 2. 新增改动对既有红线的回归核查

- **CardTargetContext 严格透传**：新增 helper 均基于 `target` 参数（`approval_diff_expand_key`），未引入任何 `active_thread_id` / `active_remote_thread` / `latest_selection` 读取；`resolve_target_harness` / `resolve_unique_remote_workspace_id` 仅查 `remote_host_states`、`pinned_remote_thread_cache`、本地 `threads` / `viewing_archived_thread`（`mod.rs:946-1016`）。`settle_interaction` 调用点均具名传入 host/workspace/thread/interaction，无活动指针猜测。
- **防双击与终态**：状态机未放宽；`handle_core_error` 只作用于 `Submitting` 且 `candidates.len() == 1`；`settle_interaction` 仅置 `Settled` 不重放；`render_approval_body` 仅签名增加 `Option<HarnessKind>`，提交按钮与备注行为未变。
- **15px / SVG / Toast**：新增代码未引入新的 `.text_size(` 或 `svg(` 调用；`approval.rs` 新 helper 无 UI 文字；Toast 仍唯一走 `push_card_toast`（`mod.rs:741-746`）。
- **范围与编译**：增量仅触及 `features/cards/{approval,mod,tests,tool_group}.rs`，未越界；S 已确认 rustfmt/check/118 测试通过。

---

## 3. Round 2 残余备注（P2，非阻断）

### P2-R2-1 并发歧义时 fail-closed 可能丢失一次失败恢复机会（需后续 core/桥接或超时兜底）

- 场景：两个本地审批 A、B 同时在途，核心对 A 的 `ResolveApproval` 报错（裸 operation），此时观察器 `handle_core_error` 见到 2 个候选而 fail-closed（`mod.rs:695-737`）；随后 B 正常结算，A 的唯一失败错误已被丢弃，`Error` 不会重发，A 将永久停留在 `Submitting`（按钮禁用，无重试入口）。
- 评估：这是消除“无关错误误解锁”后的固有权衡，209 白名单内无法从裸 `operation` 区分 A/B，当前策略以安全为先且符合 R1 建议；不阻断本轮放行。但建议后续由 S 协调在 `bridge/core` 的本地 `Resolve*` 错误 `operation` 附带 `(thread_id/interaction_id)`，或在 209 侧评估“挂起歧义错误 + 明确收敛规则”的超时/人工恢复机制，并补并发失败+另一张后结算的回归测试。

### P2-R2-2 远端零提交记录时（仅备注/草稿）的外部结算清理可能残留

- `install` 收到 `RemoteInteractionResolved` 时经 `resolve_unique_remote_workspace_id` 解析 workspace（`mod.rs:992-1016`）。若该远端线程既不在 `remote_host_states.threads` 也不在 `pinned_remote_thread_cache`，且本地从未 `begin_submission`（用户只填了备注/草稿），`shared_workspace_id` 为 `None`；`settle_interaction` 的 `matched_keys` 为空，清理兜底要求 `k.shared_workspace_id.is_none()`（`mod.rs:632-642`），带 workspace 的 `approval_notes` / `question_drafts` 键不会被清理。
- 影响：极小规模的状态残留（不泄漏提交锁，`Submitting` 情况因唯一 `base_matches` 仍可结算）；可考虑在远端结算事件中附带 workspace（若事件字段允许）或在无匹配记录时按 `(host, thread, interaction)` 且唯一 workspace 键清理。

### P2-R2-3 `render_tool_call_group_card` 忽略 `_theme` 并整表克隆 `records`

- 位置：`tool_group.rs:1443-1459`。
- `_theme` 参数被忽略，闭包内改用全局 `current_theme()`（`tool_group.rs:1465`），与其他直接调用方按传入 `theme` 渲染的 API 语义不一致（测试/多主题场景可能误用）；同时 `records.to_vec()` 每次整组克隆（含 `ToolPayload::Command.output`、Diff hunks），长转录/大输出场景存在不必要的克隆开销。
- 建议：若坚持闭包取全局主题，删除 `theme` 参数并更新调用约定（避免“传了但不用”的陷阱）；或将主题/轻量 `tool_header` 快照（已有 `tool_header` 可裁剪大载荷）移入闭包。

### P2-R2-4 新增直接渲染测试的两处“名义覆盖”缺口

- `direct_render_...`（`tests.rs:1176-1547`）：测试注释（当地注释）声称覆盖 approval 的 “submitting” 状态，但实际未对相关 key 调用 `begin_submission`，仅渲染了 pending、None harness 与 resolved；`render_question_body` 未直接渲染 `Submitting`/`Failed`/resolved 状态。
- `render_tool_call_group_card` 返回 `dynamic`（`tool_group.rs:1462`），构造元素不会执行闭包（同 R1 结论，NSH `dynamic` 仅包装 `Region::Dynamic`），因此该测试仍未执行组卡 collapsed/expanded 内部渲染；建议将 `render_tool_call_group_card_inner` 提为 `pub(crate)` 直接调用，或在测试中挂载/展平 dynamic，并补 submitting/resolved 状态的直接渲染断言。
- 静态字号守卫（`tests.rs:893-902`）仍只检查 `caption_size`/`ui_sm_size` 字样；可进一步禁止未知 `.text_size(` 参数（仅白名单 `px(ui_px)`/`px(code_px)`/字面量 ≥15）以彻底机械化。

### P2-R2-5 未在本次修复范围的 R1 其余备注仍有效

- P2-5 无 core 传输早退不置 `transport_disconnected` 的提交锁盲区（`approval.rs` / `question.rs` 即时失败检测）、P2-8 与 GPUI 基线的若干视觉/文案差异、P2-9 全局 `domain.rev` 耦合与 `207` 需在模型更新时重新调用 `CardRenderPort` 的集成约定，均未被本轮声称修复，状态保持不变，建议记入后续跟进/集成清单（不阻断 209 Round 2）。

---

## 4. 最终意见

- **Verdict: `approve_with_notes`**
- R1 P1-1 已按严格 fail-closed 语义关闭，P2-1/2/3/4/10 与直接渲染测试均已落地且由 118 测试通过背书；无新增红线违规，无越界改动。
- 建议在归档/合入记录中保留上述 P2-R2-1（并发歧义失败恢复需 core/桥接补充目标信息）与 P2-R2-2~R2-5 作为后续跟进项，无需阻塞 WO-209 合入。
