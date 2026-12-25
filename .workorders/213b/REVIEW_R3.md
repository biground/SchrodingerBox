Verdict: approve_with_notes | P0: 0 / P1: 0 / P2: 4

# WO-213b · 独立代码审查 R3（针对 R2 P1-A / P1-B 修复增量）

审查区间：`b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb..ef2be7c1e8f2075086e001af587a09f6382b959b`（增量 `5f330251..ef2be7c1`，提交 `ef2be7c`）；工作树 `wo__213b-wave2b-parent-closure`。本轮未运行任何 `cargo` / `rustc`，未修改业务源码，仅写本报告。

## 1. 独立核查与证据

- `git status --short` 为空；HEAD 确为 `ef2be7c1e8f2075086e001af587a09f6382b959b`；`git diff --check b818ff95..ef2be7c1` 无输出。
- 完整区间 `git diff --name-only` 仍严格为 15 个白名单文件（无越界）；增量 `5f330251..ef2be7c1` 仅涉及 6 个白名单文件：`bridge/dispatch.rs`、`features/cards/{approval,mod,tests}.rs`、`features/commands/tests.rs`、`features/sidebar/mod.rs`。
- 独立复跑 `rustfmt --edition 2024 --check`（全部 15 文件）：退出码 `0`。
- 增量新增生产代码 0 处 `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unimplemented!`/`unreachable!()`；增量唯一新增 `expect` 在 `commands/tests.rs`（测试代码）。冻结父层既有基线 5 处（`dispatch.rs` 2 个 `unreachable!()`、`reducer.rs` 3 个 `expect`）未新增。
- 编译/测试引用 S 串行实证：`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；`cargo test -p workbench-app-nsh --locked` 连续 3/3 轮 **266 passed / 0 failed**。本轮未重跑。

## 2. R2 遗留项复核

| R2 项 | 复核结论 | 说明 |
| --- | --- | --- |
| **P1-A** 209 卡片异步失败后无法重试 | ✅ 已闭环 | `features/cards/mod.rs:708-727` 新增 `reconcile_failed_from_shared`；`features/cards/approval.rs:131-151` 在 `try_submit_approval` 入口按共享锁状态协调：`InFlight` 仍拒绝，`Failed(msg)`/`None` 且 domain 仍 `Submitting` 时先置 domain `Failed` 再 `begin_submission`，随后正常派发并重新获取新 token。测试 `cards/tests.rs:1592-1640` 已改为经真实 `try_submit_approval` 在断连后重试并断言仅发送 1 笔相反决定；`1646-1681` 覆盖耗尽后真实卡片重试与旧 token 无法影响新在途锁；`1683-1706` 覆盖 CoreError 后真实卡片重试。 |
| **P1-B** 背压耗尽后审批/导入永久锁死（无生产 Cancel 入口） | ✅ 已闭环 | `dispatch.rs:1580-1650` 将 `newly_exhausted` 拆分为 `terminal_exhausted`（`ImportLocalSessions` / 审批命令）与 `manual_exhausted`（其他写命令）。terminal 项**不再进入 `exhausted_backpressure`**：审批按 `take_queued_approval_attempt` + `fail_interaction_submission_if_attempt` 精确置 `Failed`；导入按 `pop_pending_import_batch` 精确取批次 seq，匹配 receipt 后写 `import_terminal_failure` 并清 receipt；提交 `dirty.overlay/transient/workspace/toast` 并显示明确错误 Toast（同时清 `toast_action`）。`manual_head_blocked` 按剩余 `exhausted_backpressure` 重算，后续 pending 仍可推进。测试 `cards/tests.rs:1638-1681` 断言耗尽后 `exhausted_backpressure` 为空、shared 为 `Failed`、Toast 可见且真实卡片可立即重试；`commands/tests.rs:2329-2376` 断言导入耗尽后 `exhausted_backpressure` 为空、`importing=false`、`error_message` 有值、来源清空且重试只发送 1 笔新导入。 |
| **P2-2** `sidebar.focus_search` 渲染期提前消费旧 `ElementRef` | ✅ 已闭环 | `features/sidebar/mod.rs:681-720`：真实 OS 分支（`try_os().is_some()`）不再在渲染构建阶段同步消费标志，而是统一排 16ms 延迟任务；定时器内 `take_pending_focus_search` 后，窄屏只使用 `narrow_focus_target` 且不回退主 rail 旧节点，宽屏调用 `focus_sidebar_landmark(false)`，失败才回退 `focus_region(Sidebar)`；非 OS 测试环境维持原同步分支。 |
| **P2-4** 真实入口补测 | ⚠️ 大部分已补 | 已补：209 卡片真实 `try_submit_approval` 断连/耗尽/CoreError 重试（`cards/tests.rs`）、导入耗尽真实解锁与重试（`commands/tests.rs:2329-2376`）、P1-14 `awaiting.dispatched == false` 拒绝消费（`commands/tests.rs:2452-2496`）。仍缺鼠标点击行/遮罩关闭焦点路径测试（见 P2-4 残留）。 |

## 3. P1 阻塞项（0）

未发现新的 P0/P1。R2 两项 P1 均已通过真实生产入口修复并由测试覆盖；无死锁、无重复审批/导入重放、无越权改动。

## 4. P2 备注项（4，均非阻断）

### P2-1 · P2-3 残留：共享 `coord.last_error` 仍被多消费者写入（R1/R2 已记录，未在本轮处理）
- `bridge/reducer.rs:3223`（SearchThreads CoreError）仍写 `coord.last_error`；`bridge/dispatch.rs:569`、`644`（read release / recovery reason）同样写共享槽。生产已无读取方（侧栏/调色板分别使用隔离 error 槽），仅白名单外既有 `bridge/mod.rs` 测试仍断言该槽，因此不影响实际隔离行为；若后续迁移既有测试，可彻底移除以完全闭合契约措辞。

### P2-2 · 预检上下文生命周期仍依赖 128 上限淘汰（R1 P2-9 / R2 P2-3 延续）
- `bridge/dispatch.rs:3657-3688` 仅对 `Ready`、`StaleLocked`、`Blocked` 调用 `remove_preflight_context`；`NeedPage`/`Loading`/用户放弃或换稿产生的旧 context 仍保留至 `store/mod.rs:1936-1941` 的 `len>=128` 淘汰。属有界资源/边界问题（128 上限），不影响当前功能正确性。

### P2-3 · `CoreEvent::Error` 解锁路径仍不清理队列中的审批 attempt/命令（R2 P2-5 延续）
- `store/mod.rs:2192-2198` 的 `fail_interaction_submissions_on_core_error` 仅移除 attempt token 并置 `Failed`，未像断连/耗尽路径那样清理 `queued_approval_attempts` 及可能的背压队列项。正常单笔流程中排队命令尚未发送不会收到 Core 错误，当前难以触达；作为后续防御性加固可将 CoreError 解锁与队列清理统一。

### P2-4 · 少量测试盲区（不影响本轮通过）
- P2-6 的修复已覆盖键盘 Accept 与代码层的鼠标/遮罩分支，但自动化仅断言键盘 Accept（`commands/tests.rs:2477-2500` 区域），鼠标点击行与遮罩关闭后的焦点恢复未单独覆盖。
- P2-2 的延迟焦点修复依据 `RefTarget.attach` 提交时序与代码路径确认，headless 测试无法真正验证 OS 元素节点 attach/focus；建议真机回归时补一次「折叠侧栏→Ctrl+K 执行 `sidebar.focus_search`」与「窄屏抽屉关闭→执行」的实机确认。
- 架构边界说明（P2-1 `to_json_value`/`from_json_value` + encode/decode、P2-2 `UiStore` 落点与 213e 派工同步、P2-7 211 预清状态交 213c）本轮维持接受，不计入缺陷。

## 5. 红线与兼容性

| 检查项 | 结论 |
| --- | --- |
| 白名单/工作树/`git diff --check` | ✅ 15 文件严格白名单；状态干净；无空白错误 |
| 格式 | ✅ 独立 `rustfmt --edition 2024 --check` 退出码 0 |
| 禁止命令 | ✅ 未运行 `cargo`/`rustc`；引用 S 的 266 passed 实证 |
| 新增生产禁用调用 | ✅ 0；仅测试含 `expect` |
| 向下兼容 | ✅ 未删除/改型既有公开字段/导出；新增公开成员均向后兼容（原有兼容性说明不变） |
| 死锁/重复派发 | ✅ 断连/耗尽均先移除后解锁；attempt token 防旧取消误伤新尝试；无队列重放 |

## 6. 终审决定

`Verdict: approve_with_notes`（P0: 0 / P1: 0 / P2: 4）。R2 两项 P1 已按真实生产入口闭环，S 串行实证 266 passed / 0 failed 且无新增红线问题；剩余 4 项均为非阻断的契约遗留/防御性加固/测试与真机确认备注，可在后续工单或合并前实机抽查中跟进。
