# R-205f Round 2 增量复审报告

```text
REVIEW 205f 4fd782b32bdaf8ac3f95e2368beed0ed29317417 approve_with_notes
Checked HEAD: 4fd782b32bdaf8ac3f95e2368beed0ed29317417
Branch: wo/205f-stage1-r5-closure
Base: 3416adf68181f930a304e4bf2a81df97edc08239 (R1 approve_with_notes, 0 P0 / 0 P1 / 5 P2)
Verdict: approve_with_notes
P0: 0
P1: 0
P2: 1
```

**结论：R1 所列 5 项 P2（P2-1 … P2-5）在本提交中均已按建议修复，且各自带有对应的回归断言（P2-4 除外，见 §3）。未发现新的 P0/P1。** 仅剩 1 项非阻塞 P2（`is_remote_create_verification_reminder` 重新引入本地化文案子串匹配，属可维护性债务），以及 2 项 P3 观察。

---

## 1. 身份、范围与证据

| 核验项 | 结果 |
|---|---|
| Worktree / 分支 | `D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__205f-stage1-r5-closure`，`wo/205f-stage1-r5-closure` |
| HEAD | `4fd782b32bdaf8ac3f95e2368beed0ed29317417`（唯一提交 `fix(app-nsh): clear R-205f R1 five P2 notes (P2-1..P2-5)`），`git status --porcelain` 为空 |
| 增量补丁一致性 | `git diff 3416adf..4fd782b` 的 SHA-256 = `dc463fb8910f7bbe859dea922b42331ef2a7d1d5aa106616665064cc7977e809`，与 `205f/REVIEW_DIFF_R2.patch` **逐字节一致** |
| 改动范围 | 仅 3 个文件：`bridge/dispatch.rs`（+53/−17）、`bridge/pump.rs`（+53/−3）、`bridge/mod.rs`（+291，全部位于 `#[cfg(test)] mod tests`，首个 hunk 在 9892 行，模块起于 51–52 行）。`#[test]` 数量仍为 42（净增 0）；`store/mod.rs`、`recovery.rs`、`reducer.rs` 无增量 |
| 审查方式 | 严格只读静态推演：未运行 cargo/rustc/rustfmt/测试/应用，未改动业务源码与 Git 状态。唯一写入为本报告 |

**S 串行验证事实（取自任务书，审查者未复跑）**：`rustfmt=0`；`cargo check -p workbench-app-nsh --bins --tests --locked` EXIT=0（0 warnings）；连续 5/5 次默认多线程 `cargo test -p workbench-app-nsh --locked` 均 `92 passed; 0 failed; 0 ignored`（0.58s）。

---

## 2. R1 五项 P2 逐项复核

### P2-1 `paired_peers` 为空时误丢有效 `OpenRemoteThread` — **已修复**

- 位置：`dispatch.rs:198–216`。
- 实现：`peer_valid = model.paired_peers.is_empty() || model.paired_peers.iter().any(|p| p.host_id == *host_id && !p.revoked)`；`latest_selection` / `active_remote_thread` 目标校验保持不变。
- 安全性复核：Core 的 `SetPairedPeerRevoked` 发送 `list_paired_peers(true)`（含 revoked 记录，`crates/core/src/command/dispatch.rs:2254–2272`），因此**撤权**时 `paired_peers` 非空且命中 `revoked` → 仍判无效；**移除**最后一个配对时列表虽变空，但 `PairedPeerRemoved` 分支先执行 `converge_active_target_after_removal` 把 `latest_selection` 收敛到后继（排除被移除 host），`matches_remote` 不命中 → 仍判无效。R2-06 既有矩阵（撤权/移除/归档 × B 驻留/未驻留）语义不受影响。
- 回归断言：`mod.rs:14678–14720`（`r4_r2_06_...` 内）：空 `paired_peers` 下 `SelectThread(peer-early/rem-early)` 真实背压入队 1 条 → 恢复容量 → `retry_backpressured_commands == 1` → `sent == [OpenRemoteThread{peer-early, rem-early}]`。✓

### P2-2 活动重载超时 abort 后被 defer 的 Transcript 分页静默滞留 — **已修复**

- 位置：`pump.rs:1620–1686` `fail_fenced_reads_on_recovery_abort` 的 `else` 分支。
- 实现：`deferred_until_active_reload_thread.take()` 取出 `T`；若 `queued_older_transcript` / `queued_newer_transcript` 的 `thread_id == T`，则清空该项、`bump_generation(PageConsumer::Transcript, direction)`（使在途旧回包失效）、`dropped = true`；`dropped` 时写 `fence_notice_active = false`、`last_error = Some(reason)`、重算 `active_page_request`，并 `commit_dirty(workspace + transient)`。仅触达 Transcript 域，Inspector 队列不受影响；`deferred` 为 `None` 或无匹配排队时严格 no-op。
- 边界复核：
  - 断连（`base_op == "CoreDisconnected"`）与栅栏仍在（`any_fenced`）路径语义未变（仍走 `fail_all_reads_on_disconnect` / 未确认 abort）。
  - 该分支在 `check_recovery_timeout`、in-band `Failure`、`recovery_failure_hook`（`RecoveryRetryExhausted` 等）三处均可达，且 `reason` 即失败文案，满足「明确告知等待方」。
  - `bump_generation` 仅影响 `PageConsumer::Transcript` 的该方向；defer 期间 `take_next_queued` 会跳过 Transcript，故同方向不可能存在属于其它线程的有效在途请求，无副作用。
  - `deferred` 为 `Some(T)` 但队列已空（无等待方）时不写 `last_error`、不置 dirty，避免虚假错误。
- 回归断言：`mod.rs:12971–13140`（`r4_r2_04_...` 第 7(a) 组）：无本地标签 → `InitialStateLoaded` 后 `stage == AwaitingActiveThreadReload`、`deferred == Some("thr-def-abort")`、`queued_older/newer_transcript` 均在；超时 abort 后断言 `deferred` 为 `None`、`unconfirmed_live_channel_lag == false`、两条队列均为空、`last_error.is_some()`，且 `workspace_rev` / `transient_rev` 均前进。✓

### P2-3 `UiIntent::NewThread` 先 notify 后 invalidate 导致多派发旧分页 — **已修复**

- 位置：`dispatch.rs:2196–2203`。
- 实现：顺序改为 `invalidate_page_consumer_and_pump(ui, PageConsumer::Transcript)` → `ui.notify_recovery_target(None, None)`，与 `SelectThread` / `dispatch_select_for_tab_key` / `converge_active_target_after_removal` 一致。
- 机制复核：invalidate 先清空 `queued_older/newer_transcript` 并 bump generation；随后 `recovery_target_hook` → `update_user_target` → `finish_recovery` → `sync_deferred_page_reload_outside_batch`（`pump.rs:1588`）虽仍会清 `deferred` 并尝试提升，但队列已空 → 零派发、零多余往返。
- 回归断言：`mod.rs:13142–13187`（第 7(b) 组）：安装生产钩子，`InitialStateLoaded` 后 `deferred == Some("thr-nt-def")`，切 `UiIntent::NewThread` 后断言 `recovery.stage == Idle`、`sent_nt.is_empty()`、`queued_older_transcript.is_none()`。✓

### P2-4 `DispatchCore(SelectThread / SelectThreadAtSeq)` 未走 `dispatch_navigation_command` — **已修复**

- 位置：`dispatch.rs:2932–2934`（`UiIntent::DispatchCore` 的 `match &**cmd` 新增分支）。
- 实现：`UiCommand::SelectThread { .. } | UiCommand::SelectThreadAtSeq { .. } => dispatch_navigation_command(ui, (**cmd).clone())`，与 `OpenRemoteThread` 分支对齐，使 `DispatchCore` 注入的本地选择命令在 `AwaitingActiveThreadReload` 期间同样附着 `RecoveryCommandMeta`（受理 / 背压 / 重试前校验统一）。
- 兼容性复核：无恢复钩子时 `query_active_reload_recovery_meta` 返回 `None`，退化为与原先 `dispatch_core_command` 完全等价的 `dispatch_core_command_with_tracking(..., None, None, None, ...)`；无通道时两者同样调用 `fail_all_reads_on_disconnect`。位置在分页分支之后、`OpenRemoteThread` 之前，不遮挡其它命令。
- 未新增定向断言（R1 已注明当前无生产方构造 `DispatchCore(SelectThread*)`，仅测试可用）；既有 `mod.rs:5376` 一带的 `DispatchCore(OpenRemoteThread)` 用例未受影响。属可接受的最小验证范围。

### P2-5 `Custom(acknowledge)` 畸形 payload 回退与 `cleared == 0` 提示残留 — **已修复**

- 位置：`dispatch.rs:2066–2074`、`dispatch.rs:3397–3440`。
- 实现：
  1. `payload` 分流：`Some(raw)` 仅走 `parse_remote_workspace_payload(Some(raw))`（畸形/空串返回 `None` → 不执行确认，不再静默回退当前目标）；`None` 才回退 `current_remote_draft_workspace_target(ui)`。
  2. `acknowledge_unresolved_remote_creates`：`cleared == 0` 时若 `last_submit_rejection` 命中 `is_remote_create_verification_reminder`（`dispatch.rs:3399–3404`），同样清空并 `commit_dirty(composer + transient)`。
- 文案子串核对：三处子串均对应仓库内真实文案——`reducer.rs:3091`「…已保留待核验保护…」、`reducer.rs:3117`「…已保留防误认保护…」、`dispatch.rs:3264`「远端工作区仍有未确认的旧创建结果…」。当前无漂移。
- 回归断言：`mod.rs:9892–9940`（`r4_r2_03_...` (3b) 内）：畸形非空 payload 后断言 `unresolved` 队列长度仍为 1（未被误清）；无 payload 确认清空后，手工写入核验提示并调用 `acknowledge_unresolved_remote_creates`（返回 0）断言提示被清空。随后 Z 认领断言保留。✓

---

## 3. P2 观察项（非阻塞）

### P2-1（新）`is_remote_create_verification_reminder` 以本地化文案子串判定提示归属
- 位置：`dispatch.rs:3399–3404`。
- 现象：R3 的 `fence_notice_active` 曾专门把「脆弱的文案子串匹配」替换为类型化标志（`store/mod.rs` 注释明示）；本次为清理 `cleared == 0` 的提示而重新引入 3 个硬编码中文子串匹配。当前三处文案与子串一一对应、且同仓共置，实际风险低，但一旦文案改写/本地化即静默失效（提示清不掉，不产生错误行为）。
- 建议：在 `UiStore` 增补类型化标记（例如 `transient.remote_create_verification_notice: bool`），由 `reducer.rs:3091/3117` 与 `dispatch.rs:3264` 置位、由 `acknowledge`/`finish`/成功对账清零；或至少把三处文案提取为同模块常量供设置方与判定方共用。

---

## 4. P3 观察项（不计入裁决）

1. **`cleared == 0` 清提示与「槽仍过期」的语义张力**（`dispatch.rs:3420–3436`）：当 `ExpiredAwaitingVerification` 槽仍活动、未决队列为空时调用 `acknowledge_unresolved_remote_creates`，会清掉「已保留待核验保护」提示，而创建仍被该槽阻塞（需 `finish_expired_create_verification`）。这是 R2 任务书明确要求的行为，仅提示后续 208/UI 层可在确认后回显「仍有待核验槽」的独立状态。
2. **`Some("")` / 纯空白 payload 的行为变化**（`dispatch.rs:2066–2072`）：R1 时空串会回退到当前远端目标，现在视为畸形而 no-op。当前无生产调用方传空串，可接受；若 208 需要「显式空 payload = 当前目标」，应在 UI 侧改传 `None`。

---

## 5. 测试隔离与工程纪律复核

- `bridge/mod.rs` 全部 4 个 hunk（9892、9903、12935、14431）均在 `mod tests` 内；`#[test]` 数 42 未变。
- 新增块均位于带 `PrefsTestGuard::with_prefs` 的既有测试函数内：`r4_r2_03_...`（8996 起）、`r4_r2_04_...`（11397 起，第 7 组位于 `owner.dispose()` 之前）、`r4_r2_06_...`（13978 起）；块首均 `update_ui_preferences(|p| *p = UiPreferences::default())`，无锁序倒置。
- 新增测试使用的生产入口与 R1 一致（`install_driver_recovery_hooks`、真实 `UiIntent`/`handle_intent`、真实 `PumpDriver::process_frames`、真实 `Backpressure` 返回），未引入仅测试可用的旁路。
- `pump.rs` 新增 `PageConsumer` 导入仅用于 `bump_generation` 参数；`fail_fenced_reads_on_recovery_abort` 的 `else` 分支无 RefCell 重入：`page_coordinator` 可变借用与 `active_page_request` 为不同 RefCell，`commit_dirty` 在借用释放之后。
- 未发现残留的死代码、未使用导入或 `unwrap`/`expect` 新增点。

---

## 6. 放行决定

- **R-205f R2 裁决：`approve_with_notes`（P0=0，P1=0，P2=1，P3=2）。**
- R1 的 5 项 P2 已全部闭合，且 P2-1 / P2-2 / P2-3 / P2-5 均有针对性断言，断言内容与 R1 建议逐条对应；P2-4 为等价路由对齐，无生产方构造，无回归面。
- 唯一 P2 为可维护性债务（文案子串匹配），不影响 R5 四组 P1 闭合结论与安全边界，不阻塞 `F-Stage1` Round 6 终审；建议纳入 216/217 观察项。
- 建议终审以 `4fd782b32bdaf8ac3f95e2368beed0ed29317417` 为增量目标，复核 S 的串行验证记录与 42 份三口径散列（本轮未改动 `store/mod.rs`、`recovery.rs`、`reducer.rs`，共享父文件仅 `dispatch.rs` / `pump.rs` 有生产改动）。
