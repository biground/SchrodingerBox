# WO-209d · F-Wave2A Round 3 唯一残留 P1（R3-P1-01）独立轻量审查（R-209d）

Verdict: approve

P0: 0 / P1: 0 / P2: 2

**审查人**　R-209d　　**日期**　2026-12-25
**Worktree**　`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__209d-wave2a-r3-closure`
**分支**　`wo/209d-wave2a-r3-closure`
**基线**　`1afc7b479790415c34718660a87568a51ca3d530`
**待审 HEAD**　`191d8f2994cf1726bea708ed4e03e420ccd9afd6`（单提交 `191d8f2`）

**结论：R3-P1-01 反例路径已从根因处闭合，4 步反向时序回归测试严格对应 `AUDIT_REPORT_R3.md §3` 的验收顺序，显式解除暂停入口保持完整；改动严格限定 2 个白名单文件，无共享父文件改动，未发现新引入 P0/P1。建议放行。**

---

## 1. 取证范围与纪律边界

| 检查 | 结果 |
|---|---|
| HEAD 核对 | `git rev-parse HEAD` = `191d8f2994cf1726bea708ed4e03e420ccd9afd6`，与任务书一致 |
| 工作区 | `git status --short` 为空（完全干净） |
| 基线..HEAD | 仅 1 个提交 `191d8f2 fix(composer): preserve queue pause across ordinary enqueue (WO-209d / R3-P1-01)` |
| 变更文件 | 严格 2 个白名单文件：`crates/app-nsh/src/features/composer/queue.rs`（+3/−2）、`crates/app-nsh/src/features/composer/tests.rs`（+243）；零 `store/mod.rs` / `bridge/*` / 其他 feature 域 / `Cargo.*` 改动 |
| 补丁卫生 | `git diff --check 1afc7b4..HEAD` 退出码 0；无调试输出/占位符 |
| 主监督 S 串行复验（外部证据，本审查未重跑） | `rustfmt --edition 2024 --check` exit 0；`cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；多线程 `cargo test -p workbench-app-nsh --locked` 连续 3 轮 **197 passed / 0 failed**（较 209c 的 196 净增 1 个新用例） |
| 本审查行为 | **仅只读**：`git log/diff/show` 与源码阅读；**未运行任何 `cargo`/`rustc`，未修改任何业务源码** |

行号均以待审 HEAD 为准。

---

## 2. 核查要点逐条结论

### 2.1 `queue.rs` `enqueue_with_meta` 不再解除暂停 —— 通过

- `crates/app-nsh/src/features/composer/queue.rs:129-137`：原第 130 行 `self.paused_owners.remove(&owner_key)` 已删除，仅保留注释说明「普通入队严格保留 `owner_key` 上已有的用户停止暂停」，随后将条目 `push_back` 入队。
- 全量 `paused_owners` 写点复核（`queue.rs:83,158-167,218,226,241,247,778,840` 与 `mod.rs` / `dock.rs` / `preflight.rs`）：
  - **解除暂停仅剩**：`resume_owner`（`queue.rs:166-168`）被 `resume_queue_for_owner`（`queue.rs:413-427`，“恢复队列”按钮 `dock.rs:1773-1794`）、`dispatch_queued_item_now`（`queue.rs:437-447`，“立即发”）、`dispatch_all_queued_for_owner`（`queue.rs:500-505`，“发送全部”）以及 `preflight.rs:595-618` 父层 `Accepted | QueuedBackpressure` 接管的显式新回合直接发送调用；`clear_owner`（`queue.rs:218`，线程归档）与 `clear_remote_host`（`queue.rs:226`，Peer 移除/撤销）做生命周期清理。四条规格允许的解除入口均完整保留。
  - **新增暂停**：停止点击 `dock.rs:2387`（与 `R2-P1-02` 一致）、停止回执/错误保持暂停 `mod.rs:226,238,248,260,381,389`、批量结算 `queue.rs:778`。`push_front`/`remove_item` 均不再隐式改写暂停态。
- 显式新回合/立即发路径未受误伤：线程空闲时普通 Enter 走 `trigger_composer_submit_with_mode` 的非排队分支 `submit_with_preflight`（`dock.rs:512-555`），父层接管后仍解除暂停；运行中 `Ctrl/Cmd+Enter` bypass-queue 直发同理；运行中 “+” / `ForceQueue` / running `SteerOrQueue` 走普通入队，按规格保留暂停。暂停态下 UI 仍通过 `dock.rs:1624,1773-1794` 的 `queue_paused && !queued_items.is_empty()` 展示“恢复队列”按钮，普通入队后用户有明确出口。

### 2.2 新增 4 步反向时序回归测试 —— 通过

`crates/app-nsh/src/features/composer/tests.rs:4702-4943`
`r3_p1_01_stop_error_followed_by_running_plus_enqueue_preserves_pause_until_explicit_resume` 使用此前已通过的远端场景夹具（在线、未归档、无待交互的活动远端线程 `r-target` 处于 Running，配对 Peer 权威在线，队列预置 `[X1, X2]`，无关可出队线程 `thr-other-ok` 预置 1 条），并已加 `ScopedPrefsTestLock` 隔离全局偏好。逐步核对：

1. **Step 1 停止点击 → 单独回放停止错误（`tests.rs:4770-4816`）**：真实 `dispatch_stop_active_turn(Some("host-p"), Some("r-target"))` 后断言 `stop_pending` 为真、`is_paused` 为真、命令恰为 `StopRemoteThread{host-p,r-target}`；随后单独 `replay_core_event(CoreEvent::Error { operation: "StopRemoteThread(host-p/r-target)" })`，断言 `stop_pending` 清除、**暂停保持**、`model.active_remote_thread.summary.state.is_running()` 仍成立（原回合仍在运行）、零发送命令。错误串格式与 `K/command/driver.rs:653` / `remote_views.rs:248` 的实际生产格式一致。
2. **Step 2 运行中 “+” 入队 Y（`tests.rs:4818-4851`）**：经真实 `handle_composer_text_change(..., "remote-Y")` + `trigger_composer_submit_with_mode(..., ComposerSubmitMode::ForceQueue)`（与 `dock.rs:2174` 运行中 “+” 的 `force_queue = target.is_running` 路径等价，实际派发 `UiIntent::QueueDraft` → `enqueue_draft_for_composer` → `enqueue_with_meta`），断言仍 `is_paused` 为真、`stop_pending` 为假、所有发出命令均为 `SaveDraft`（零发送）、活动稿清空、队列内容严格为 `["remote-X1","remote-X2","remote-Y"]` 且前两项与入队前快照逐字段相等。**该断言在修复前必然失败**（旧 `paused_owners.remove` 会把 `is_paused` 翻成 false），属真实反例门禁。
3. **Step 3 同批 `Completed`（`tests.rs:4853-4894`）**：`replay_core_event_batch([RemoteThreadUpdated(r-target, Completed), ThreadStateUpdated(thr-other-ok, Completed)])`（均 `was_user_stop=false`）后断言：总命令恰 1 条且为 `SubmitPrompt{thread_id: thr-other-ok, content: "other-ok"}`；T 保持暂停、`items_for(r_target_key)` 与 `[X1, X2, Y]` 快照逐字段相等（ID/载荷/顺序均不变）；`thr-other-ok` 队列清空。覆盖“无关目标恰发 1 条、T 零发送”。
4. **Step 4 显式恢复后仅交付 X1 一次（`tests.rs:4896-4939`）**：`resume_queue_for_owner` 返回 true、暂停解除、**单独恢复不立即发送**（零命令且队列仍为 3 项）；随后 `dispatch_queued_item_now(..., X1 的 queue_id)` 返回 `Some(Dispatched)`，恰 1 条 `SendRemoteThreadPrompt{host-p, r-target, content: "remote-X1"}`，剩余队列逐字段等于 `snapshot[1..]`（`[X2, Y]` 完整保留顺序）。

结论：测试严格覆盖 `AUDIT_REPORT_R3.md §3` 验收顺序 1→2→3→4，且走真实 dispatch + reducer + commit_dirty + UI 效果观察器回放，而非手工修改内部状态。

### 2.3 新引入 P0/P1 核查 —— 无

- 仅删除一行无条件 `paused_owners.remove`，不涉及任何共享父层签名、契约或数据结构变更；`PendingSubmitSnapshot`、`dispatch_stop_active_turn` 等既有接口未动。
- 可能受影响的既有行为逐项排查：
  - 既有关停/预检/断连测试（`tests.rs:4431-4631,4635-4700` 等）仍通过 S 的 197/197 串行多轮验证；
  - 线程/主机生命周期清理路径（`clear_owner`/`clear_remote_host`）保留暂停集合回收，无残留键导致后续误拦截新 owner（owner key 局部唯一）；
  - 父层拒收/断连时 `dispatch_queued_item_now`/`dispatch_all_queued_for_owner` 在派发前先解除暂停（`queue.rs:444-445,502-504`）属规格允许的显式用户动作，行为与 209c 审查结论一致。

---

## 3. 非阻断观察（P2）

1. **暂停态在队列清空后仍保留**：`paused_owners` 只在显式恢复/立即发/发送全部/父层接管新回合/归档或主机清理时移除；用户“停止 → 队列被逐条移除或清空 → 之后运行中再追加”时，新条目仍会继承暂停并依赖可见的“恢复队列”按钮（`dock.rs:1773-1794`，条件为 `queue_paused && !queued_items.is_empty()`，追加后即出现）。行为符合 209d/209c 规格（普通入队不得自行解除暂停），仅提示后续可评估是否在空队列清理暂停集合的 UX 影响，不影响本次放行。
2. **“发送全部”解除暂停未纳入本条新用例**：Step 4 以 `resume_queue_for_owner` + `dispatch_queued_item_now`（立即发）验证显式恢复与单条交付；`dispatch_all_queued_for_owner` 的 `resume_owner`/`stop_pending_threads.remove`（`queue.rs:500-505`）本次未改动，且既有测试仍通过，但新用例未单独断言该分支。属测试覆盖度提示，非缺陷。

---

## 4. 验证边界

本审查为独立静态审查：逐行核对 `1afc7b4..191d8f2` 完整差异、`queue.rs` 全部 `paused_owners` 读写点、`dock.rs`/`preflight.rs` 显式解除暂停调用链及新测试断言与真实派发路径的对应关系，并采信 S 提供的串行 `rustfmt` / `cargo check` / 3 轮 197 通过实证。未自行编译、跑测试或操作 GUI。

**放行意见：R3-P1-01 关闭，建议 `approve`。**
