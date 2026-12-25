# WO-209 Round 1 独立对抗性代码审查报告

**Verdict: `request_changes`**

- 工单：`209` — Wave 2A 交互式卡片与工具聚合工厂（`features/cards/**`）
- 审查人：R-209（Round 1）
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__209-feature-cards`
- 分支 / HEAD：`wo/209-feature-cards` @ `472ea9caad0f6f90c084531df1c76b75522ad067`（已核对）
- 冻结基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查范围：`.workorders/209/REVIEW_DIFF_R1.patch`（7,139 行）及 worktree 中 `crates/app-nsh/src/features/cards/{mod,approval,question,diff,plan,tool_group,humor,tests}.rs`；对照基线 `crates/app/src/cards/mod.rs`、`crates/core/src/harness/agy.rs`、`crates/app/src/composer/mod.rs`、`crates/app/src/layout/transcript.rs`、`crates/app-nsh/src/{contracts,store,bridge}` 只读核查。
- 合规声明：本次审查**只读**；未修改任何业务源码；**未运行 `cargo` / `rustc`**；`git diff --name-status 209552c5..HEAD` 确认仅新增/修改 `features/cards/**` 下 8 个文件，42 份冻结父文件零改动，worktree 工作区干净。
- 说明：主监督 S 已报告的串行 `rustfmt --check`、`cargo check`、3 次 `cargo test (113 passed; 0 failed)` 结果仅作为事实引用，本报告不重复执行。

---

## 0. 结论摘要

- **P0：无**。未发现 `CardTargetContext` 被绕过（7 个生产文件中零 `active_thread_id` / `active_remote_thread` / `latest_selection` 读取）、未发现 15px/13px 字号红线违规、未发现自建 Toast 覆盖层或未着色 SVG。
- **P1：1 项（阻断通过）**——`CoreEvent::Error` 解锁提交锁的匹配作用域不精确：本地审批/问答错误会批量解锁**所有线程**中处于 `Submitting` 的同类型卡片；远程错误未按 `shared_workspace_id` / `interaction_id` / 提交种类隔离，且缺少目标参数时为全量放开（`mod.rs:585-633`）。直接违背派工书/审查任务书“错误作用域精确匹配，防无关错误误解提交锁导致重发”红线，且现有单测完全未覆盖本地 `CoreEvent::Error` 路径。
- **P2：10 项**（详见 §2），包括：未知 harness 回退 Codex 导致非 Codex 远端审批卡误显示“本会话始终允许”、审批 Diff 展开键缺 host/workspace 隔离、`settle_interaction` 漏匹配 `shared_workspace_id`、`CardDomainStore` 若干映射无界增长、无 core 传输分支下提交锁永久卡死、静态单测/渲染单测存在“空转”或漏测、**任务书所写 174 条趣味文案与基线实测 159 条不一致**（实现与基线逐字符串 1:1 一致，无实际缺失）、与 GPUI 基线的若干视觉/文案差异、全局 `domain.rev` 耦合及导出组卡缺少响应式订阅。
- 其余核心业务（会话级放行规则、Myers O(ND) 多 Hunk Diff 与 400 行折叠、问答组装/取消、计划卡摘要与分段条、工具组/回合过程聚合、趣味文案 7 池 159 条、单次点击复制、全局 `cx.store.toast` 复用、防双击状态机本体）经逐行比对与基线高度一致，质量良好。只需修复 P1（并建议顺带处理 P2-1/P2-2/P2-6 的测试缺口）即可复审通过。

---

## 1. P1 级发现（阻断项）

### P1-1 `CoreEvent::Error` 恢复提交锁的作用域过宽，可能因无关会话/无关操作报错而误解锁并重复提交

**位置：**
- `crates/app-nsh/src/features/cards/mod.rs:585-633`（`CardDomainStore::handle_core_error`）
  - 本地审批：`mod.rs:591-601`
  - 本地问答：`mod.rs:602-611`
  - 远程交互：`mod.rs:613-631`，其中 `None => true` 位于 `mod.rs:624`
- 观察器接线：`crates/app-nsh/src/features/cards/mod.rs:849-872`
- 对照核心事件生产端：`crates/core/src/command/dispatch.rs:400`（本地 `Resolve*` 失败仅以 `operation: op` 裸名称发出，无任何 target 后缀）；`crates/core/src/command/dispatch.rs:341-345 / 351-355 / 370-374`（写回失败同样只带裸 `op`）；`crates/core/src/command/remote_views.rs:602,1097`（远程错误固定为 `ResolveRemoteInteraction({host}/{tid})`，不含 interaction_id / workspace_id / 操作种类）。

**问题证据（逐行）：**

```rust
// mod.rs:591-611
"ResolveApproval" | "ResolveApprovalForSession" => {
    for (k, rec) in map.iter_mut() {
        if k.host_id.is_none()
            && rec.kind == SubmissionKind::Approval
            && matches!(rec.status, SubmissionStatus::Submitting)
        {
            rec.status = SubmissionStatus::Failed(message.to_owned());
            unlocked += 1;
        }
    }
}
"ResolveQuestion" | "ResolveMultiQuestion" | "CancelQuestion" => {
    for (k, rec) in map.iter_mut() {
        if k.host_id.is_none()
            && rec.kind == SubmissionKind::Question
            && matches!(rec.status, SubmissionStatus::Submitting)
        { ... }
    }
}
```

- 本地分支只判断 `host_id.is_none()`、`kind`、`Submitting`，**完全没有匹配 `shared_workspace_id` / `thread_id` / `interaction_id`**。由于核心对本地 `Resolve*` 错误只上报裸 `operation`（如 `"ResolveApproval"`），任何一条本地审批报错都会把**所有本地线程**中所有处于 `Submitting` 的审批卡批量置为 `Failed`，并弹出一条全局错误 Toast（`mod.rs:635-645`）。问答分支同理，一次 `CancelQuestion` 错误会解锁全部本地在途问答。

- 远程分支 `mod.rs:613-630`：

```rust
"ResolveRemoteInteraction" => {
    let parsed_target = target_arg.and_then(|arg| arg.split_once('/'));
    for (k, rec) in map.iter_mut() {
        ...
        let matches_target = match parsed_target {
            Some((err_host, err_tid)) => h == err_host && k.thread_id == err_tid,
            None => true, // ← 无目标参数时全量解锁所有远端提交
        };
```

  - 匹配条件缺 `shared_workspace_id`（key 中明明有，`mod.rs:396-410`）、缺 `interaction_id`、缺 `SubmissionKind`；
  - `target_arg == None` 时 `matches_target = true`：一次不带 `(host/tid)` 的 `ResolveRemoteInteraction` 错误会解锁**全部主机/全部线程**的远端进行中提交；
  - 同一远端线程若有两个并发审批/问答卡，任一卡报错会把同线程另一张仍在等回执的卡也置 `Failed`。

**影响（对抗性场景）：**
1. 用户在本地线程 A 点击“批准”并进入 `Submitting`（已派发、等一次性回执）；同时线程 B 的 `ResolveApproval` 在核心侧触发 `CoreEvent::Error("ResolveApproval", …)`（例如 DB 写入错误或写回 harness 失败，`dispatch.rs:341/351/370/400`）。观察器会把线程 A 的卡也改成 `Failed` 并显示“提交失败（可重试）”，重新放开批准/拒绝按钮（`approval.rs:245-476` 的禁用仅依据 `submission_status`）。用户可能再次点击批准甚至改点拒绝，造成**重复提交 / 决策冲突**，违背“已受理待回执绝不重发”与“作用域精确匹配失败恢复”红线。
2. 远程同 `host/thread` 的两个交互卡存在同类交叉解锁；缺少 target 的错误则跨主机全解锁。
3. 当前 `tests.rs` 只覆盖了“单一远端交互 + `ResolveRemoteInteraction(host-1/same-tid)` 错误”场景（`tests.rs:202-276`），本地 `CoreEvent::Error` 完全无测试；`resolved_card_cannot_be_resubmitted_and_local_disconnect_unlocks_retry`（`tests.rs:310-357`）仅用伪造 `transport_disconnected=true` 模拟即时失败，不经过 `handle_core_error`，因此该缺陷未被 113 个测试捕获。

**修复建议（在 `features/cards/**` 白名单内可完成）：**
- 本地分支必须 fail-closed：当错误 `operation` 无法携带/解析出目标身份时，**仅当同类型本地 `Submitting` 记录唯一存在时**才允许将其置为 `Failed`；存在多个候选时**不得批量解锁任何无关会话**（可保持等待回执，或仅在有待处理交互的线程唯一命中的前提下解锁）。如果要做到真正的逐卡精确匹配，需要 `bridge`/`core` 在 `CoreEvent::Error.operation` 中附带 `thread_id/interaction_id`（超出 209 白名单，请交由主监督 S 协调或按 fail-closed 保守处理）。
- 远程分支：`parsed_target == None` 时必须 fail-closed（不匹配任何记录），并同时匹配 `host_id + thread_id + shared_workspace_id`；若能进一步从 `operation` 或待处理模型判别 `interaction_id` / 提交种类则一并匹配，否则至少保证“多条候选时不解锁”。
- 必补单测：
  1. 本地线程 A 审批 `Submitting` 时注入 `CoreEvent::Error { operation: "ResolveApproval", .. }`，若还有其他本地线程 B 的审批 `Submitting`，验证不会全部解锁（最好验证 A/B 中仅唯一候选或不解锁的约定行为）；
  2. 同 host/同 thread 两个不同 `interaction_id` 的审批/问答同时 `Submitting`，一个错误不得解锁另一个；
  3. `ResolveRemoteInteraction`（无括号 target）不得解锁任何远端记录；
  4. `shared_workspace_id` 不同的同 host 同名 `thread_id` 互不影响。

---

## 2. P2 级发现（非阻断，但建议随修复/复审一并处理）

### P2-1 未知 harness 回退 `Codex` 会使非 Codex 远端/本地审批卡误显示“本会话始终允许”

- 位置：`crates/app-nsh/src/features/cards/mod.rs:801-827`（`resolve_target_harness`）；消费处 `approval.rs:169`。
- 证据：远端仅在 `model.remote_host_states[host_id].threads` 中查找线程摘要，查不到即 `return HarnessKind::Codex`（`mod.rs:812`）；本地查不到也回退 `Codex`（`mod.rs:827`）。而核心 `apply_remote_thread_opened_with_pending` 在打开远端线程时只更新 `entry.threads` 中**已存在**的摘要，**不会插入缺失项**（`crates/core/src/model/mod.rs:5704-5713`）。因此通过收件箱/待处理交互/搜索等入口打开的远端线程可能不在侧栏缓存列表中，`resolve_target_harness` 回退为 Codex；若该远端线程实际是 `Agy`/`Pi`，`approval_target_supports_session_allow`（`approval.rs:31-42`）会错误返回 `true`，UI 展示“本会话始终允许”按钮，违背 `WO-091` 仅 Codex 支持的规则。
- 建议：将 harness 解析改为 `Option<HarnessKind>`，无法从权威模型（`remote_host_states` / 精确匹配 `(host_id, thread_id)` 的远端线程摘要，或本地 `threads`/`viewing_archived_thread`）确认时 **fail-closed 隐藏会话级放行按钮**；不要读活动指针猜测来源。补一条“远端 agy 线程不在侧栏列表时隐藏会话级允许”的单测。

### P2-2 审批卡 Diff 展开状态键缺 `host_id` / `shared_workspace_id`

- 位置：`crates/app-nsh/src/features/cards/approval.rs:189`：`format!("approval-diff:{}:{}:{ix}", target.thread_id, card.id)`。
- 影响：跨主机同名 `thread_id` 且卡片 id 相同时会共享“展开全部”状态，与任务书强调的跨主机同名 `thread_id` 隔离口径不一致（仅影响 UI 展开态，不影响提交目标）。
- 建议：复用完整 `(host_id, shared_workspace_id, thread_id, card.id, ix)` 作为键。

### P2-3 `settle_interaction` 匹配漏掉 `shared_workspace_id`

- 位置：`crates/app-nsh/src/features/cards/mod.rs:523-527`、`543-545`、`552-555`；而 `InteractionSubmissionKey`（`mod.rs:395-410`）包含 `shared_workspace_id`。
- 影响：理论上若同一 host 下不同共享工作区出现同名 thread_id + interaction_id，会跨工作区结算并清空备注/草稿。虽然当前 thread_id 通常全局唯一，但应保持键全字段一致匹配。
- 建议：`settle_interaction` 入参增加 `shared_workspace_id: Option<&str>` 并在 submissions/notes/drafts 三处统一四元组比较；remote 事件桥接处已有 host/thread，可按现有模型取 workspace 或在匹配时接受 `Option<Option<&str>>`。

### P2-4 `CardDomainStore` 多处映射只增不减，存在长期会话无界增长风险

- 位置：`mod.rs:452-459` 字段声明；`submissions` 在 `begin_submission` 插入（`mod.rs:499-505`），`settle_interaction` 仅把状态改为 `Settled`（`mod.rs:530-536`）从不删除；`diff_full_expanded`、`tool_expanded`、`tool_output_budgets`（`mod.rs:712-764`）按“线程/工具/Diff”键永久保留，线程关闭或转录页淘汰时不清理。
- 影响：单个条目很小，不属于 per-token 泄漏；但长时间使用、跨大量会话/工具调用后随交互数线性增长。任务书第 4 点要求确认“无无界内存泄漏风险”，严格意义上不满足。
- 建议：在 `UiStore` 信号可观察的线程关闭/切换钩子处清理对应线程键，或为 `tool_expanded` / `tool_output_budgets` / `diff_full_expanded` / `submissions` 加容量上限/LRU；`Settled` tombstone 可保留最近 N 条即可防止旧卡重发。

### P2-5 无 core（或测试未注入 command sink）时即时失败检测存在盲区，可能永久卡在“提交中…”

- 位置：`approval.rs:113-126`、`question.rs:276-289` 依赖 `transport_disconnected` 与 `exhausted_backpressure` 的前后变化；但 `dispatch_core_command` 在 `!has_live_command_transport` 分支 `crates/app-nsh/src/bridge/dispatch.rs:124-127` **直接返回 `Err(Disconnected)` 而不置位 `transport_disconnected`**。
- 影响：在真实运行时若 `cx.store.core.is_none()`（未挂载核心）且标志此前为 `false`，派发后 `now_disconnected == false`，`try_submit_*` 返回 `Dispatched` 并把卡片锁在 `Submitting`，用户既看不到错误也无法重试（按钮禁用）。注意不能简单在单测中把 `core.is_none()` 一律判失败（现有单测用 `emit` 假闭包且 `core=None`），建议由 205/桥接层显式反馈派发失败（或对 `cx.emit` 之外的真实派发路径给出可检测结果），并补“无核心通道时提交失败可重试”用例。

### P2-6 单测有效性缺口：懒执行 `dynamic` 未实际渲染卡片主体；字号静态门禁对流式变量“空转”

- 证据 1：`NshCardRenderPort::render_interaction_card` / `render_transcript_card(ToolCall)` 返回 `dynamic(...)`（`mod.rs:1078-1083`、`1101-1106`），而 NSH `dynamic` 只是包装 `Region::Dynamic` 闭包（`third_party/nsh/nsh-core/src/element/flow.rs:241-243`），构造元素时**不会执行**闭包。因此 `tests.rs:812-825` 的冒烟测试只验证了“构造了一个元素”，`render_interaction_card_view` → `render_approval_body` / `render_question_body` / `render_unified_diff_file` / `render_tool_call_rail_item` 的运行时逻辑（含 `unwrap`、builder 组合、条件分支）均未被实际挂载执行；`render_question_body` 甚至没有任何直接渲染测试。
- 证据 2：字号静态检查 `tests.rs:893-903` 用 `split(".text_size(px(")` + `parse::<f32>()`，但 7 个生产文件目前**全部**使用 `px(ui_px)` / `px(code_px)` 变量，无字面量数字，导致该断言当前是**空转通过**，将来若有人写成 `.text_size(px(theme.typo.caption_size))` 或 `.text_size(px(12.))`（后者会捕获、前者不会）均可漏检；`active_thread` 守卫也仅检查两个字符串（`tests.rs:851-859`）。
- 证据 3：测试缺失项还包括：本地 `CoreEvent::Error` 作用域恢复（即 P1-1 缺陷）、同 host/thread 多交互隔离、`shared_workspace_id` 隔离、单问单选/自由文本提交、`format_unified_diff_for_copy` 与复制 Toast 联动、超过 `MYERS_MAX_EDIT_DISTANCE` 的降级回退路径、非 Codex 远端 harness 的 UI 门禁、工具组失败/部分失败/运行中 badge 全分支等。
- 建议：增加直接构造并渲染 body 的测试（或在测试中实际挂载/展平 `dynamic`）；把字号门禁升级为检查所有 `.text_size(` 参数来源（禁止 `theme.typo.caption_size` / `ui_sm_size` / 任何 `< 15.0` 字面量，代码行仅允许 `card_code_font_px`）；补齐上述边界测试。

### P2-7 趣味文案数量口径冲突：任务书/DISPATCH 写 174 条，权威基线实际为 159 条，实现与基线 1:1 完全一致

- 任务书：`.workorders/209/DISPATCH.md:15,31,37`、`REVIEW_TASK_R1.md:34`、`TICKET.md:1` 均写“174 条”。
- 基线事实：`crates/app/src/cards/mod.rs:1527-1701` 共 7 池；同文件基线测试 `wo_095_humor_pools_have_159_unique_nonempty_lines`（`crates/app/src/cards/mod.rs:4067-4086`）断言池长度为 `[34, 35, 20, 15, 25, 15, 15]`、唯一总数 **159**。
- 实现事实：`humor.rs:15-193` 的 7 个常量逐条字符串与基线完全一致（我用脚本对 7 个数组做集合/序列比对，`same == True`，共 159 条、无重复非空），`tests.rs:692-708` 也按 159 校验。
- 结论：按“对照 `crates/app/src/cards/mod.rs` 1:1 还原”的要求，实现**没有缺失基线文案**；但若验收口径坚持“174 条”，则存在 15 条来源不明/潜在缺口。请主监督 S 裁决：修正任务书数字为 159，或指出额外 15 条文案的权威出处。当前不按 P0/P1 缺陷计，但必须在验收记录中显式澄清。

### P2-8 与 GPUI 基线的 1:1 视觉/文案细微差异（记录入 PARITY_MATRIX，不影响功能）

- 审批 Diff 行号：基线单列行号（`crates/app/src/cards/mod.rs:431-470`），新实现双列 old/new 行号（`diff.rs:815-851`）；符合派工书“增删行号”，但属于有意的视觉差异。
- 展开按钮文案：基线“显示全部 N 行”（`cards/mod.rs:335`），新实现“展开全部 N 行”（`diff.rs:651`）。
- 运行态脉冲动画：基线 `pulse_icon_if_animated` 用于交互卡 gutter（`cards/mod.rs:3038-3053`）、工具组 header（`cards/mod.rs:1977-1982`）、工具行（`cards/mod.rs:757-762`）；新实现均改为静态 `render_card_svg`（`mod.rs:937`、`tool_group.rs:1511`、`tool_group.rs:1715`），且审批按钮 sweep 动画（`cards/mod.rs:3260-3286`）未迁移。
- 计划卡几何：基线 header 高 34 / 分段宽 62 / 段高 4 / 复选框 16 / 步骤列表 max_h 196（`crates/app/src/composer/mod.rs:3439,3477,3521` 与 `3588` 附近）；新实现为 min_h 38 / 宽 68 / 高 5 / 复选框 18 / max_h 220（`plan.rs:129,169,178,290,330`）。
- 工具成功态图标色：基线 `theme.text_ghost.opacity(0.75)` + hover 提亮（`cards/mod.rs:744-754`），新实现 `theme.text_muted`（`tool_group.rs:806-810`）。
- 建议：以上属 95%–97% 区间内可接受差异，但请在 `PARITY_MATRIX` 或工单回报中登记，避免后续 F-Wave2A 复核时误判为漏移植。

### P2-9 全局 `CardDomainStore.rev` 触发所有已挂载卡片/工具 dynamic 重算；`card` 快照在闭包内不感知模型侧 resolution 更新

- 位置：`mod.rs:453`、`475-478`；`set_approval_note` / `set_question_free_text` 每次按键均 `bump()`（`mod.rs:655-658`、`692-709`）；`render_interaction_card` 的 `dynamic` 只读 `domain.rev` 和 `theme_mode`（`mod.rs:1078-1083`），工具行同样（`mod.rs:1101-1106`）。
- 影响：不是 per-token 重排（满足性能红线），但审批备注/问答自由文本逐键输入会令长转录中所有已挂载的卡片/工具 dynamic 全部重算，转录工具调用很多时可能产生输入卡顿。另外 `card` 在调用 `render_interaction_card` 时被克隆进闭包（`mod.rs:1074-1075`），若 `207` 缓存行元素且未在模型 `InteractionCard.resolution` 变化时重新调用 `CardRenderPort`，仅靠 `domain.rev` 可能无法刷新外部结算后的卡片终态（提交路径会因 `settle_interaction` bump 而刷新，但外部解决且无本地提交记录时不会）。
- 建议：按 `InteractionSubmissionKey`/tool key 拆分局部 Signal 以隔离重算；在文档中明确 `207` 必须在模型更新时重新调用 port，或让 dynamic 订阅 model 的卡片版本/信号。

### P2-10 导出的工具组/回合过程渲染函数自身不订阅 `domain.rev`，子工具行点击展开可能无刷新

- 位置：`tool_group.rs:1440-1532`（`render_tool_call_group_card` 直接渲染 `render_tool_call_rail_item`，未包 `dynamic`）；子行点击写入 `domain.toggle_tool_expanded` 并 `bump()`（`tool_group.rs:821-850`、`mod.rs:739-748`）。
- 影响：`207` 若直接调用 `render_tool_call_group_card` 且未订阅 `card_domain_store(store).rev`，展开组后点击子工具行不会触发 UI 重渲染（`render_turn_process_card` 由 `207` 自管展开态则无此问题）。虽然 `card_domain_store` 已公开可用，但契约未在文档中写明。
- 建议：在这两个导出函数内部统一包一层 `dynamic` 读取 `domain.rev`/主题信号，或在函数文档与 `207` 派工书中显式要求调用方订阅 `CardDomainStore.rev`。

---

## 3. 红线与正向核查通过项（带证据）

### 3.1 `CardTargetContext` 严格透传（F5 / R2 §四 / R4 §4）——通过

- 审批决策严格由 `target` 构造：`approval.rs:53-81` 的 `ApprovalDecision { host_id: target.host_id.clone(), shared_workspace_id: target.shared_workspace_id.clone(), thread_id: target.thread_id.clone(), interaction_id }`，调用链 `approval.rs:99-116` 使用 `InteractionSubmissionKey::from_target(target, &card.id)` 与 `target`；本地与远端会话放行编码均符合规则（本地置 `for_session=true` 交由 `dispatch.rs:4197-4207` 生成 `ResolveApprovalForSession`，远端显式编码 `encode_session_approval_note`，见 `approval.rs:64-70`；`dispatch.rs:4185-4218` 决策分派核对无误）。
- 问答提交（单问/多问/取消）全部由 `target` 组装：`question.rs:147-239` 三条分支均写入 `target.host_id / shared_workspace_id / thread_id` 与 `interaction_id`；`try_submit_question`（`question.rs:244-279`）使用 `InteractionSubmissionKey::from_target`；多问答案组装与 base 基线 `transcript.rs:2700-2850` 及核心 `validate_and_apply_multi_answers`（`crates/core/src/model/cards.rs:870-915`）语义一致；取消分支对多问生成空答案数组，使 `bridge/dispatch.rs:4224-4245` 正确映射为 `CancelQuestion`。
- 提交隔离键完整四元组：`mod.rs:395-410` 包含 `host_id / shared_workspace_id / thread_id / interaction_id`，跨主机同名 `thread_id` 互不干扰（单测 `tests.rs:202-276` 已证）。
- 生产 7 文件 grep 无 `active_thread_id`、`active_remote_thread`、`latest_selection` 读取；`resolve_target_harness`（`mod.rs:801-827`）与 `resolve_remote_host_label`（`mod.rs:831-842`）均只按目标查表，不读活动指针；`focused_interaction_id` 仅用于“已从收件箱定位”展示（`mod.rs:890-891`、`1019-1035`），不参与提交路由。

### 3.2 提交中态防双击、终态锁定与不自动重放——部分通过（除 P1-1 外）

- 状态机：`SubmissionStatus::{Idle, Submitting, Settled, Failed}`（`mod.rs:418-437`）；`begin_submission`（`mod.rs:489-509`）对 `Submitting/Settled` 返回 `false`，重复点击不会再次派发；`try_submit_approval` / `try_submit_question` 先判 `card.is_resolved()` 返回 `AlreadyResolved`（`approval.rs:95-97`、`question.rs:250-252`）；问答在 `begin_submission` **之前**先校验草稿完整性，避免未完成草稿误锁（`question.rs:257-274`）。
- 终态结算：`install(cx)` 观察器收到 `CoreEvent::InteractionResolved` / `RemoteInteractionResolved` 后调用 `settle_interaction`（`mod.rs:852-866`）置终态并清理备注/草稿（`mod.rs:511-563`）；观察器内**没有任何 dispatch/重放调用**，不会因恢复、重挂载或切换会话自动重放。
- UI 防双击：审批三个按钮在 `is_submitting` 时移除 `on_press` 并降透明、显示“已提交，等待回执…”（`approval.rs:258-361`、`425-475`）；问答 Submit/Cancel 同样在提交中禁用并显示徽标（`question.rs:329`、`446-558`）；备注输入 `readonly(is_submitting)`（`approval.rs:232`）。错误态重新显示“提交失败（可重试）”条并恢复按钮（`approval.rs:541-565`、`question.rs:570-595`）。
- 即时失败检测覆盖正常断开/背压耗尽（`approval.rs:120-136`、`question.rs:283-299`），但存在 P2-5 无 core 盲区与 P1-1 作用域过宽问题。

### 3.3 15px 最小字号 / 13px Diff 代码字号 / SVG 显式着色 / Toast 复用——通过

- 字号钳制工具：`CARD_MIN_UI_FONT_PX = 15.0`、`CARD_MIN_CODE_FONT_PX = 13.0`（`mod.rs:83-95`）。全目录 grep 所有 `.text_size(`（生产 7 文件共 60+ 处）均使用 `px(ui_px)` 或 `px(code_px)`，无任何 `theme.typo.caption_size` / `ui_sm_size` 直用，也无字面量 `< 15`；输入框 `approval.rs:233`、`question.rs:898` 亦为 `ui_px`；Diff 行号/标记/代码/hunk header 均为 `code_px >= 13`（`diff.rs:820-870`）。图标尺寸 12–15 属图形尺寸，不受文字字号红线约束。
- 所有内联 SVG（`CardIcon::markup` 的 24 个图标）统一经 `render_card_svg`（`mod.rs:249-257`）显式 `.text_color(color)`，源码中仅此一处 `svg(...)`；无任何裸 `svg()`。
- Toast 严格复用全局 `store.toast`：`push_card_toast`（`mod.rs:365-382`）与 `bridge/reducer.rs:4204-4211` 采用相同的 `show_deduped + schedule_toast_expiry + toast_rev` 模式；卡片内无任何 `render_toast_overlay` 或自建顶层；复制按钮经 `copy_text_with_toast`（`mod.rs:386-391`）在 OS 引擎存在时写剪贴板（`try_os()` 模式与 `window/mod.rs:71`、`shell/mod.rs:341` 一致），随后弹去重 Toast。

### 3.4 1:1 业务完整性对照基线——通过（除 P2 记录项）

- 审批规则：`approval_target_supports_session_allow`（`approval.rs:31-42`）与基线 `crates/app/src/cards/mod.rs:3193-3208` 完全相同（仅 Codex + Command/FileChange/Elicitation/Permissions，拒绝 Confirm 及 Agy/Pi）；`session_approval_submission_note`（`approval.rs:47-49`）与基线 `cards/mod.rs:3210-3213` 相同；可选备注输入为派工书新增要求，点击批准/会话允许/拒绝均携带该 `target` 的备注。
- 问答规则：单问单选/多选、`allow_free_text`/`multiline`、多问分项 `Vec<QuestionPromptAnswer>` 与取消均与基线 `transcript.rs:2700-2980` 对齐；`toggle_vec` 与核心 `QuestionPromptItem::toggle_option`（`crates/core/src/model/cards.rs:769-793`）行为一致；多问校验与统一修剪语义与 `validate_and_apply_multi_answers` 一致。
- Myers Diff：`diff.rs:56-184` 的 `compute_myers_line_ops` 与 `crates/core/src/harness/agy.rs:3636-3730` 逐行等价（相同 `MYERS_MAX_EDIT_DISTANCE=2048` 截断降级、相同回溯索引、相同先删后插归并）；`build_myers_unified_diff`（`diff.rs:190-420`）与 `agy.rs:3734-3900` 等价（`\r\n`/`\r` 归一化、预/后缀去公共、3 行上下文、相邻/重叠 Hunk 合并、标准 `@@ -a,b +c,d @@` 头）；`plan_diff_render_lines`（`diff.rs:410-437`）与基线 `cards/mod.rs:180-199` 完全一致（默认 400 行、跨 Hunk 截断、`visible_hunks` 语义一致）；新增“复制”按钮与 `format_unified_diff_for_copy`（`diff.rs:428-440`）满足派工书单次点击复制要求。
- 计划卡：`summarize_plan_snapshot` 的计数与焦点摘要（`plan.rs:31-71`）与基线 `composer/mod.rs:3383-3399` 一致（使用核心 `sanitize_single_line_summary`）；`plan_progress_segment_colors`（`plan.rs:74-101`）与基线 `composer/mod.rs:3404-3422` 一致（≤10 项按状态着色，>10 项 8 段比例条）；步骤清单状态图标/标签与基线一致。
- 工具组/回合过程：`ToolGroupKind::from_record`、`ToolGroupAggregateStatus::from_counts`、`SummaryStatus`（`tool_group.rs:150-390`）与基线 `cards/mod.rs:990-1208` 一致；`summarize_tool_call_group`（`tool_group.rs:441-575`）与基线 `cards/mod.rs:1257-1395` 逐行等价（状态计数、`category_breakdown`、headline/subtitle/active/failed、diff 统计、时长格式化）；`TurnProcessSummary` 与 `summarize_turn_process`（`tool_group.rs:583-742`）与基线 `cards/mod.rs:2142-2306` 逐行等价；`tool_header`、`tool_sentence`、`failure_label`、`output_page_end`、`output_text`、`group_sentence` 与基线 `cards/mod.rs:600-705,1833-1855` 一致；输出分页 32KB/200 行安全边界与“继续加载/复制已展示内容”语义对齐。
- 趣味文案与开关：`humor.rs` 7 池共 159 条与基线字符串逐条一致（见 P2-7）；`pick_humor_quip` FNV-1a 64 实现与基线 `cards/mod.rs:1738-1744` 一致；`single_tool_rail_humor_copy`（WaitingUser 优先于 Thinking/ThoughtDone、仅 collapsed）、`format_running_footer_humor`、`resolve_collapsed_humor_pool`、`format_collapsed_process_sentence`（关闭时返回标准技术句）、`format_collapsed_tool_group_sentence`、`format_collapsed_turn_process_sentence` 均与基线 `cards/mod.rs:1747-1885,2308-2338` 一致；`tool_group.rs:782,1471,1679` 通过 `cx.store.preferences.get().humorous_process_copy` 控制开关。
- 性能：卡片 `dynamic` 仅订阅 `domain.rev` 与 `theme_mode`（`mod.rs:1078-1083,1101-1106`），未订阅任何 per-token 流式信号，无 per-token 全量重排；`card_domain_store` 按 `Weak<UiStore>` 精确绑定并自动淘汰已释放 store（`mod.rs:776-796`），测试间隔离良好。相关长期增长/全局 rev 耦合见 P2-4、P2-9、P2-10。

### 3.5 单测有效性总评

已有 10 组单测（`tests.rs` 共 916 行）整体覆盖了派工书主干清单，断言具体、不空泛：
- `approval_while_viewing_thread_b_dispatches_strictly_to_card_target_a`（`tests.rs:156-200`）：设置 `active_thread_id=thread-B` 后提交 A，断言决策 `thread_id=A`、备注与 `for_session=false` 正确；
- `cross_host_identical_thread_id_isolation_and_error_recovery`（`tests.rs:202-308`）：验证双 host 同名 thread 独立提交、重复点击拦截、远端 scoped 错误只解锁 host-1、全局 Toast 生效、终态 `Settled` 后拒重发；**但未覆盖本地 `Error` 与同 host/thread 多交互（见 P1-1）**；
- `resolved_card_cannot_be_resubmitted_and_local_disconnect_unlocks_retry`（`tests.rs:310-357`）、`session_allow_rules_match_codex_only_and_marker_encoding`（`tests.rs:359-427`）、`multi_question_submission_assembly_cancellation_and_dedup`（`tests.rs:428-578`）、`plan_card_summarizes_progress_segments_and_renders_cleanly`（`tests.rs:579-625`）、`myers_multi_hunk_diff_accuracy_and_large_diff_line_folding`（`tests.rs:627-688`）、`tool_group_and_turn_process_aggregation_and_humor_pools`（`tests.rs:690-799`）、`card_render_port_smoke_renders_and_reuses_global_toast_only`（`tests.rs:801-835`）、`static_source_guards_typography_target_context_toast_and_svg_tinting`（`tests.rs:837-916`）均为有效断言。
- 主要有效性缺口已在 P2-6 列出（懒 `dynamic` 未执行主体渲染、字号门禁对变量空转、本地 Error/多交互/单问路径/复制格式化/Myers 超限降级等未覆盖）。

---

## 4. 复审（Round 2）检查清单

1. **必须**：修复 P1-1 并在 `tests.rs` 增加：
   - 本地 `CoreEvent::Error` 不会跨线程解锁无关 `Submitting` 卡片；
   - 同 host/同 thread 两个不同 `interaction_id` 的卡片错误互不影响；
   - 无 target 的 `ResolveRemoteInteraction` 错误不解锁任何记录；
   - 不同 `shared_workspace_id` 的同 host/thread 隔离。
2. **强烈建议**：P2-1（未知 harness fail-closed 隐藏会话级放行）与对应单测；P2-2/P2-3 键一致性修复。
3. 明确 P2-7 的 159 vs 174 文案数量口径（由主监督/需求方裁决，代码侧当前与基线 1:1）。
4. 视产能处理 P2-4 清理策略、P2-5 无 core 失败反馈、P2-6 渲染测试与字号门禁加固、P2-9/P2-10 响应式订阅与文档约束。
5. 复审时重新确认 `git diff --name-status <基線>..HEAD` 仍仅限 `crates/app-nsh/src/features/cards/**`，并由 S 串行复跑 `rustfmt --check`、`cargo check -p workbench-app-nsh --bins --tests --locked` 与本域定向测试。
