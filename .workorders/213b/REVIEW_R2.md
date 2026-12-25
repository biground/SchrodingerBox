Verdict: request_changes | P0: 0 / P1: 2 / P2: 5

# WO-213b · 独立代码审查 R2（针对 R1 修复增量）

审查区间：`b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb..5f330251e5664c9c7adcbebf8bdc1318f9efd58a`（增量 `1e07e410..5f330251`，提交 `5f33025`）；工作树 `wo__213b-wave2b-parent-closure`。本轮未运行任何 `cargo` / `rustc`，未修改业务源码，仅写本报告。

## 1. 独立核查与证据

- `git status --short` 为空；`git diff --check b818ff95..5f330251` 无输出；HEAD 确为 `5f330251e5664c9c7adcbebf8bdc1318f9efd58a`。
- 完整区间 `git diff --name-only` 仍严格为 15 个白名单文件（与 R1 相同，无越界）；增量 `1e07e410..5f330251` 涉及其中 10 个文件。
- 独立复跑 `rustfmt --edition 2024 --check`（全部 15 文件）：退出码 `0`。
- 新增 diff 在生产代码中 0 处 `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unimplemented!`/`unreachable!()`；新增 `expect`/`panic!` 仅位于 `#[cfg(test)]` 测试（`ports.rs`/`cards/tests.rs`/`commands/tests.rs`）。冻结父层既有基线的 5 处（`dispatch.rs` 2 个 `unreachable!()`、`reducer.rs` 3 个 `expect`）未被本单新增，行号仅随改动平移。
- 编译/测试引用 S 串行实证：`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；`cargo test -p workbench-app-nsh --locked` 连续 3/3 轮 266 passed / 0 failed。本轮未重跑。
- 架构边界校准已核验并接受：P2-1（`Cargo.toml` 不在白名单且未引入 `serde`，改为 `to_json_value`/`from_json_value` + 保留 `encode`/`decode`，下游统一走 encode/decode）、P2-2（端口落 `UiStore` + `FeatureCtx` 便捷方法，下游 `213e/DISPATCH.md` 已对齐）、P2-7（211 预清状态移除交由下游 `213c`）不再计为 213b 缺陷；P2-7 作为跨工单依赖保留提示。

## 2. R1 修复项逐条复核

| R1 项 | 复核结论 | 说明 |
| --- | --- | --- |
| **P1-1** 审批锁/队列残留重放 | ⚠️ 队列重放已修，**遗留 P1-A** | `dispatch.rs:952-1038` 断连时先从 `pending_backpressure` 与 `exhausted_backpressure` 原子移除审批/导入命令再解锁；`store/mod.rs:1969-2054` 新增 attempt token 与 `queued_approval_attempts`；取消/断连/发送成功按 token 精确清理；`cards/tests.rs:1516-1714` 覆盖队列断连重试只发 1 笔、过期 token 不解锁、取消解锁、远端 CoreError。**但见 P1-A**：异步失败/取消只更新共享锁，未同步 `CardDomainStore`，209 卡片 UI 无法重试；**且见 P1-B**：背压耗尽改为保持 `InFlight` 等待不存在的生产 Cancel 入口。 |
| **P1-2** 导入批次序号误判/重复 | ✅ 队列与序号主体已修 | `pending_import_batches`/`exhausted_import_batches` 与队列 1:1 平行维护（`store/mod.rs:2253-2302`），`allocate_import_dispatch_seq`/`record_import_dispatch_receipt_with_seq` 绑定批次；`release_terminal_command_locks` 按被取消 exhausted 命令 ordinal 取原始 seq（`dispatch.rs:930-945`）；`fail_queued...` 先移除再 drain 序号（`952-1033`）；`LocalSessionsImported`/`CoreEvent::Error(ImportLocalSessions)` 清理 receipt（`reducer.rs:2934-2937,3186-3192`）；`commands/mod.rs:193-213` 仅消费匹配 origin batch_seq 的失败。**但见 P1-B**：耗尽不再写 terminal failure 且无生产取消入口导致弹窗锁死。 |
| **P2-3** P1-14 细节 | ⚠️ 部分修复 | 已严格 `awaiting.dispatched == true` 才消费（`palette.rs:961-964`）；unsolicited fallback 已写 `sidebar_search_result_generation`（`reducer.rs:637-643`）；但共享 `coord.last_error` 仍保留（见 P2-1）。 |
| **P2-4** 断连调色板错误消费 | ✅ 已修 | 新增 `try_consume_palette_search_error`（`commands/mod.rs:246-273`），在 `sync_overlay_transitions` 的 palette open 路径消费（`336-340`），CoreError observer 复用同一逻辑；测试 `commands/tests.rs:2409-2450` 覆盖断连后清 awaiting 并显示 `search_error`。 |
| **P2-5** `sidebar.focus_search` 展开后聚焦 | ⚠️ 机制已加但真实 OS 路径存疑（P2-2） | 新增线程局部 one-shot pending flag、`render_sidebar_full_content` 消费与 16ms 兜底（`sidebar/mod.rs:45-79,443-469,681-708`），测试 `sidebar/tests.rs:1574-1614`。但见 P2-2：渲染构建阶段直接读旧 `ElementRef` 可能提前吞标志并聚焦旧节点。 |
| **P2-6** 关闭/接受后焦点恢复 | ✅ 主体已修 | `palette.rs:1918-1935,1948-1991,2516-2521,2804-2816` 增加 `palette_row_manages_own_focus`、接受/遮罩关闭后调用 `restore_focus_after_palette_close`、鼠标点击同时检查 `overlays.palette_open`；测试 `commands/tests.rs:2452-2464` 覆盖键盘 Accept 恢复。鼠标/遮罩路径未见专门测试（P2-4 测试缺口）。 |
| **P2-8** 测试补强 | ⚠️ 明显补强但仍有盲区（P2-4） | 新增 4 个用例（cards 1 / sidebar 1 / commands 2），266 passed。仍缺 209 卡片路径重试、真实 OS 焦点挂载、生产 Cancel UI 端到端、鼠标/遮罩焦点路径。 |
| **P2-9**（R1 未列修复） | ⚠️ 未变（P2-3） | `handle_submit_draft` 仍仅 Ready/Stale/Blocked 清理 `preflight_request_contexts`，NeedPage/Loading/放弃流程依赖 128 上限淘汰（`dispatch.rs:3484-3517`、`store/mod.rs:1923-1932`）。 |

## 3. P1 阻塞项（2）

### P1-A · 异步失败/取消仅更新共享锁，209 卡片 `CardDomainStore` 仍停在 `Submitting` 导致卡片无法重试

**证据。**
- 父层异步失败路径只调用 `UiStore::fail_interaction_submission_if_attempt` / `fail_interaction_submission`：断连移除（`dispatch.rs:995-1004`）、取消 exhausted（`dispatch.rs:912-928`）。这些函数只改 `transient.shared_interaction_submissions` / `shared_interaction_attempt_tokens`，不触碰 `CardDomainStore.submissions`。
- 209 提交入口 `features/cards/approval.rs:131-136`：先检查共享锁仅 `InFlight` 时拦截，随后 `domain.begin_submission(key, Approval)`；而 `features/cards/mod.rs:551-560` 对已有 `Submitting` 记录永远返回 `false`。
- 渲染层 `approval.rs:242-250` 在共享状态为 `Failed(msg)` 时把 domain 的 `Submitting` 映射显示为 `Failed(msg)`，按钮恢复可点击（`is_submitting=false`）。用户点击后 `try_submit_approval` 因 domain 记录仍是 `Submitting` 返回 `AlreadyInFlight`，既不派发也不提示，静默无效。

**触发。**
1. 用户在 209 内联卡片点击批准，命令因背压进入队列（domain=Submitting，shared=InFlight）。
2. 后续断连触发 `fail_queued_import_and_approvals_on_disconnect`（命令被移除，shared→Failed）或用户取消 exhausted 命令（`release_terminal_command_locks`，shared→Failed）。
3. UI 卡片显示失败并可点击；但 `try_submit_approval` 在 `domain.begin_submission` 被拒，永远无法重试（除非收到 CoreEvent Error/Resolved 由 `wo-209-cards` observer 另行改 domain 状态）。这直接违反 `AUDIT_REPORT_R1.md` P1-07“失败才允许重试”。

**测试盲区。** 新增 `cards/tests.rs:1592-1640` Case A 在断连后调用原始 `handle_intent(UiIntent::ResolveApproval(...))` 重试，绕过了 `try_submit_approval`/`CardDomainStore`，因此未暴露该问题。

**修复建议。** 在 `try_submit_approval` 入口根据共享状态协调 domain：若共享状态为 `Failed(msg)` 而 `domain.submission_status(&key)` 为 `Submitting`，先调用 `domain.fail_submission(&key, msg)`（或提供专门 `reconcile_failed_from_shared`）再 `begin_submission`；或由父层提供统一解锁 hook 同步 CardDomainStore。补充“209 卡片首次入队→异步断连/取消 exhausted→再次点击卡片成功且仅发送 1 笔”的测试。

### P1-B · 背压耗尽改为保持锁定，但生产 UI 无任何取消 exhausted 命令入口，导入弹窗/审批卡片可永久锁死

**证据。**
- R2 在 `dispatch.rs:1580-1608` 处理 `newly_exhausted` 时移除了终态失败写入：审批共享锁不置 `Failed`（仍 `InFlight`，新测试 `cards/tests.rs:1662-1666` 明确断言），导入不写 `import_terminal_failure`（新测试 `commands/tests.rs:2345-2349` 明确断言 `importing=true` 保持）。
- 唯一解除途径是 `UiIntent::CancelBackpressuredCommand`（`dispatch.rs:3296-3326`）或 `RetryExhaustedCommands`（`3293-3295`）。但全仓库生产代码检索确认：**没有任何 UI/effect 派发 `CancelBackpressuredCommand`**（仅 `contracts/intent.rs` 定义与 `dispatch.rs` 处理，其余均为测试）；`exhausted_commands_rev` 也只有写入（`dispatch.rs:1597-1600` 等）而无生产订阅/渲染方。
- 耗尽 Toast 复用了 `show_backpressure_toast`（`dispatch.rs:1285-1300`）：只有一个 `"重试"` 按钮且动作是 `ToastActionIntent::RetryBackpressuredCommands`（重试 exhausted），没有任何“取消”动作；Toast 还有过期时间，过期后连“重试”入口也消失。
- 导入弹窗在 `importing=true` 时禁止所有退出路径：Esc（`commands/mod.rs:515-521`）、关闭按钮 `×` 与“关闭”按钮（`import_modal.rs:753-758,1107-1112`）、遮罩点击（`import_modal.rs:1292-1297`）全部拦截；`rescan/submit` 也在 importing 时拒绝。审批卡片则保持 `is_submitting=true`，按钮被禁用（`approval.rs:394,453,518`）。

**影响。**
- 背压耗尽时，导入命令被保留在 `exhausted_backpressure` 且 `importing` 永远为 `true`；若通道持续拥塞/Toast 过期，用户既不能取消也不能关闭弹窗，形成永久模态死锁。审批卡片同样永久显示“提交中…”。
- 这违反了 `DISPATCH.md 2.4`（“背压队列取消/耗尽的命令为 ImportSessions 时写入 `import_terminal_failure`”）、`2.2`（“Backpressure 耗尽则立即置 Failed(reason) 并写 Rejected(reason)”）以及 `AUDIT_REPORT_R1.md` P1-13“背压永不锁死弹窗 / 重试耗尽后取消”的验收前提。R2 新测试用 `handle_intent(CancelBackpressuredCommand)` 直接模拟取消，掩盖了生产无取消入口这一事实。

**修复建议（任一闭环，建议 A）：**
- A. 耗尽即终结并清理：将 `newly_exhausted` 中审批/导入命令在进入 exhausted 前/同时从 `exhausted_backpressure` 移除（或不再保留其重放能力），调用现有 `release_terminal_command_locks` 语义按各自 seq/token 写入 `Failed` / `import_terminal_failure` 并解锁，同时保留普通写命令的原有 manual-retry 队列语义；或
- B. 在允许渲染的范围内（如 `shell/layout` 或 toast 双动作/弹窗内取消按钮）真正暴露 exhausted 命令的“取消”操作，并保证取消后 `importing=false`/授权可关闭；仅保留不可达的 `UiIntent` 不算闭环。

## 4. P2 项（5）

### P2-1 · P2-3 残留：共享 `coord.last_error` 仍被多消费者写入
- `bridge/reducer.rs:3223`（SearchThreads CoreError）仍写 `coord.last_error = Some(format!("{operation}: {message}"))`；`bridge/dispatch.rs:569`、`644`（read release / recovery reason）同样写共享槽。
- R1 P2-3 明确要求移除跨消费者共享 `last_error` 污染；当前虽已无生产读取方（侧栏读 `sidebar_search_error`，调色板读 `palette_search_error`），但白名单外既有 `bridge/mod.rs` 测试仍断言它，导致契约项未完全关闭。建议确认该槽仅作兼容遗留并标注，或后续工单改为测试迁移后移除。

### P2-2 · P2-5 真实 OS 焦点时序：渲染构建期读取旧 `ElementRef` 可能提前消费 one-shot 焦点标志
- `sidebar/mod.rs:681-685` 在 `render_sidebar_full_content` 构建阶段（search_input 刚构造、新节点尚未 commit attach）就调用 `state.focus_sidebar_landmark(in_narrow_drawer)`；若返回 true 立即 `take_pending_focus_search`。
- NSH 中 `RefTarget.attach(node)` 在树提交/协调时发生（`third_party/nsh/nsh-core/src/core/components.rs:5133,7158`）；从 collapsed 紧凑竖条展开时 `focus_target` 仍指向旧的 `sidebar-rail-expand` 按钮节点（`narrow_drawer.rs:174`），因此 `node().is_some()` 为真，`focus()` 发往旧节点并返回 true，新搜索框挂载后不会再聚焦；窄屏抽屉首次打开时 `narrow_focus_target` 尚未 attach，`focus_sidebar_landmark(true)` 会回退到主 `focus_target`（紧凑竖条按钮）同样提前消费。
- 新增测试 `sidebar/tests.rs:1574-1614` 直接调用 `render_sidebar_full_content` 且走 `try_os()==None` 分支，仅验证标志被消费与 spy consumer 命中，未验证真实 OS `ElementRef` attach 后的搜索框实际获得焦点。
- 建议：`was_hidden` 时不要在同帧渲染中读旧引用直接消费标志，统一在下一帧（如 16ms/帧后回调或 post-commit effect）检查新节点再聚焦；窄屏分支避免回退到主 `focus_target` 旧节点。

### P2-3 · P2-9 未处理：预检上下文在 NeedPage/Loading/放弃流程仍只靠 128 上限淘汰
- `bridge/dispatch.rs:3484-3517` 仅对 Ready / StaleLocked / Blocked 调用 `remove_preflight_context`；`NeedPage`/`Loading`/用户换稿重试产生的新 request_id 均保留旧条目，仅由 `store/mod.rs:1924-1932` 的 `len>=128` 淘汰最小 id。长期会话可能积累陈旧上下文并存在淘汰仍活动的较老重验上下文的边界。属 R1 既有 P2，本轮未处理。

### P2-4 · 测试盲区仍在：新增用例绕过真实生产路径
- **P1-A 未测**：`cards/tests.rs:1592-1640` 断连后直接用 `handle_intent` 重试，未经 `try_submit_approval`/`CardDomainStore`，未覆盖 209 卡片无法重试问题；Case B 的取消也直接派发 `CancelBackpressuredCommand`，未经过任何生产 UI 入口。
- **P1-B 未测**：无测试验证背压耗尽后用户在生产 UI（无 Cancel intent 来源）可退出/取消；`commands/tests.rs:2330-2375` 仅验证内部 cancel intent 语义。
- **P2-2 未测**：`sidebar/tests.rs` P2-5 用例为 headless 直接渲染，无真实 `ElementRef` attach/mount 时序；`commands/tests.rs:2452-2464` P2-6 仅测键盘 Accept，未测鼠标点击行与遮罩关闭路径。
- **P2-1 未测**：P1-14 未新增“`awaiting.dispatched == false` 拒绝消费”的针对性用例（现有测试已将部分手动派发改为 `dispatch_palette_search`）。

### P2-5 · `CoreEvent::Error` 审批解锁路径未同步清理队列/attempt 记录（防御性不一致）
- `reducer.rs:3196` 与 `cards/mod.rs:1106` 调用的 `fail_interaction_submissions_on_core_error` 只在该唯一候选上置 `Failed` 并移除 attempt token（`store/mod.rs:2188-2196`），不会像断连路径（`dispatch.rs:952-1038`）那样移除对应 `queued_approval_attempts` 或队列中的 `ResolveApproval`。
- 正常单笔流程中排队命令尚未发送不会收到 Core 错误，故当前不易触达；但若出现延迟/重复的 `ResolveApproval` Error 与一个背压排队重试并存，共享锁会提前解锁而旧队列项仍可重放，且 `queued_approval_attempts` 残留旧 token。建议 CoreError 解锁时同样按 key 清理对应 queued attempt/命令或校验 token 防止跨尝试重放。

## 5. 验证与兼容性摘要

| 检查项 | 结论 |
| --- | --- |
| 白名单/工作树 | ✅ 15 文件全在白名单；`git status --short` 干净；`git diff --check` 无输出 |
| 格式 | ✅ 独立 `rustfmt --edition 2024 --check` 退出码 0 |
| 禁止命令 | ✅ 未运行 `cargo`/`rustc`；S 实证 266 passed |
| 新增生产禁用调用 | ✅ 0；测试中 `expect`/`panic!` 允许 |
| 向下兼容 | ✅ 未删除/改型既有公开字段/导出；新增字段集中在有 Default/内部构造结构（`TransientPayloads`、`ImportSessionsModalState`、`CommandPaletteState` 等），`PaletteAwaitingSearch` 新增字段仍建议下游走 `mark_awaiting*` 构造 |
| 架构边界 | ✅ 接受 P2-1 `to_json_value`/`from_json_value`、P2-2 `UiStore` 落点与下游派工同步、P2-7 交由下游 213c |

## 6. 复核结论

R2 对 R1 指出的队列重放、导入批次 seq 串扰、调色板断连错误消费、关闭焦点的修复方向基本正确，新增测试也验证了底层机制。但存在两处可达 P1 回归/残留：
1. **P1-A**：断连/取消后的失败状态只写共享 `UiStore`，未同步 `CardDomainStore`，209 卡片无提示地无法重试；
2. **P1-B**：背压耗尽不再进入失败/可退出终态，而生产代码没有 Cancel exhausted 的 UI 入口，导入弹窗与审批卡片可被永久锁死。

因此本轮裁决 `request_changes`。建议修复上述两项 P1 并补充对应真实入口测试；P2 项可在同轮或后续工单闭环。
