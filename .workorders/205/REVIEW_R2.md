## Round 2 最终裁决：**`request_changes`**

本次仍以**独立只读审查员 R-205** 身份复核：未修改任何文件、未提交、未运行 cargo/编译命令。

---

### 1. 核验精确 SHA 与范围

- 分支：`wo/205-bridge-layout-shell`
- **核验 HEAD SHA：`4a500155797e58ed636a2c502c6be1876c257b61`**（worktree `git rev-parse HEAD` 一致）
- 基准 SHA：`50b7673d6e873ed95d6221ce98765ef4e77fb73c`
- R1 SHA：`54fbbc33e708d61811ad61c5247270c6846938a0`
- 冻结 Diff：`.workorders/205/REVIEW_DIFF_R2.patch`（39 个文件；首行带 UTF-8 BOM，故按 `^diff` 统计为 38；`pump.rs`/`shell/mod.rs` 等 hunk 行数与 worktree 实际文件行数一致）
- 白名单：全部 39 个变更文件仍限于 `crates/app-nsh/src/{bridge,store,contracts,shell,features,lib.rs,main.rs,runtime.rs}`，未触及 `crates/core/**`、`crates/app/**`、`third_party/**`、`Cargo.toml`/`Cargo.lock`。
- 复核变更集：`54fbbc3..4a50015`（19 文件 +2817/-483），并抽查 R2 关键文件全文/关键路径。

---

### 2. R1 P1-1 ~ P1-8 逐项复核

| R1 项 | Round 2 状态 | 证据与结论 |
|---|---|---|
| **P1-1** 后台模式关闭主窗后托盘恢复 | **闭环** | `shell/mod.rs:170-211,226` 为 `workbench` 绑定 `.open(workbench_open)`；`shell/mod.rs:179-190` 关闭时置 `workbench_open=false`、`main_window_hidden=true` 并清空 `workbench_win_ref`；`pump.rs:834-845` 托盘 `OpenWorkbench` 置 `workbench_open=true`/`main_window_hidden=false`；窗口重挂时 `shell/mod.rs:256-259` 重新记录 `WindowRef` 并 `focus()`。 |
| **P1-2** 同批 `RemoteThreadOpened + StreamTextDelta` | **闭环** | `pump.rs:339-413` 远程 delta 走 `push_delta`；`stream.rs:294-320,340-365` `ensure_scope`/`bind_scope` 惰性绑定/切换 scope 并返回旧 scope flush，不再因 scope 不匹配静默返回空；`pump.rs:419-430` 在 `RemoteThreadOpened` 当帧内立即 `bind_scope`；批尾 `RebindRemoteStreamScope` 改用 `ensure_scope`（`pump.rs:213-219`）避免提前刷掉同批 16ms 合并；`bridge/mod.rs:538-639` 专项单测覆盖。 |
| **P1-3** 非驻留线程 flush 不误记 applied | **闭环** | `reducer.rs:29-35,67-154` 返回 `StreamFlushOutcome::{Applied, NeedsPageReload}`，`None` 时调用 `ui.mark_thread_needs_page_reload` 并置 `dirty.needs_page_reload`；`pump.rs:437-569` 仅 `Applied` 时推进 `committed_chunks`/`last_applied`；`store/mod.rs:354-365` 提供标记/清除与 `needs_page_reload_rev` 信号；`bridge/mod.rs:642-673` 专项单测。 |
| **P1-4** Lagged/缺口按域隔离、overflow 保留、generation 校验、切会话解除 | **未彻底闭环（新 P1）** | 已实现：`recovery.rs:241-268,272-311` generation 校验；`pump.rs:116-146` `arm_post_lag_baseline` 且不再 `overflow.clear()`（`pump.rs:687-694`）；`recovery.rs:181-239` 按域隔离；`recovery.rs:346-373` 切会话解除 `AwaitingActiveThreadReload`。**但发现同批快照后 delta 被误隔离丢弃（见 P1-R2-1）**。 |
| **P1-5** 退出路径封新命令/flush/补发草稿/撤托盘/后台 ≤250ms | **基本闭环，存在时序 P2** | `dispatch.rs:74-82` 封新命令（SaveDraft/Shutdown 例外）；`dispatch.rs:224-277` `begin_graceful_quit` flush 流、补发活动草稿、`set_tray(None)`、后台线程 250ms 后 `request_shutdown` + 幂等 `shutdown_core`；`shell/mod.rs:199-207` `on_app_quit` 与 `ExplicitQuit`/窗口关闭均接入。P2：`main.rs:90` 在 `run_app` 返回后立即 `shutdown_core()`，与后台线程 250ms 等待存在竞争（见 P2-1）。 |
| **P1-6** Backpressure 重试接入 | **闭环** | `pump.rs:609-632,699-756` 注册 `backpressure_retry_hook` 与 50ms 有界 timer；`dispatch.rs:90-113` Backpressure 后触发 hook；`pump.rs:699-704` 每轮泵也重试；`dispatch.rs:137-214` 幂等 5 次/可写 8 次上限与 FIFO/耗尽 Toast；`bridge/mod.rs:806-856` 专项单测。P2：`InvokeToastAction` 直接重试后未重新 arm timer（若仍拥塞，仅等下一轮 pump/事件），见 P2-2。 |
| **P1-7** UpdatePreferences 权威源一致 | **闭环** | `dispatch.rs:626-645` 先 `update_ui_preferences` 落盘/更新权威状态，再 `sync_preferences_from_authoritative` 回写 Signal；`reducer.rs:191-198` `InitialStateLoaded` 改读权威偏好；`shell/layout.rs` 与 `dispatch.rs` 粒度 setter 后均同步 Signal；`bridge/mod.rs:858-899` 专项单测。 |
| **P1-8** Stage 2 载荷/注册器/快捷键/18 层 Esc 全接线 | **部分闭环（剩余 P1 级缺口）** | 已补齐：`store/mod.rs:93-108` `TransientPayloads`、`reducer.rs` 对 Pairing/Grants/RemoteDir/File/Descendant/Scan/NextPrompts/PredictionTail/Reveal 的保留；`contracts/ports.rs:163-263,355-371` `EventObserverRegistry`/`IntentHandlerRegistry` 及 `FeatureCtx` 注册口；`dispatch.rs:280-286,592-606`；`shell/mod.rs:59-113` 17 个可执行 Esc 层完整映射；`shell/mod.rs:313-335` Settings 窗 Esc/`mod+w`；`shell/mod.rs:337-558` 已绑定 `Ctrl+Shift+N`、`Ctrl+O`、`Ctrl+Tab/Ctrl+Shift+Tab`、`Ctrl+1..9`、`Ctrl+Shift+T`、`F6/Shift+F6`。**但未聚焦选区快捷键仍未接线（见 P1-R2-2）**。 |

---

### 3. P0 / P1 Findings（阻塞项）

**P0：无。**

#### P1-R2-1（新引入，P1-4 回归）同批内“权威快照事件之后的 delta”仍被恢复隔离误丢弃
- 证据：
  - `bridge/pump.rs:176-183` 在帧循环内逐帧检查 `self.recovery.should_isolate_event(&seq_event.event)`，为真则 `continue` 丢弃；
  - `bridge/recovery.rs:181-239` 在 `initial_domain_isolated == true` 或 `isolated_local_thread/remote_thread` 匹配时返回 `true`；
  - 清除隔离只在 `pump.rs:213-247` 的 **effects 循环** 中执行（`AdvanceRecoveryInitialStateLoaded` → `recovery.rs:287 initial_domain_isolated=false`；`AdvanceRecoveryActiveThread` → `recovery.rs:346-373 finish_recovery`），而该循环在 `pump.rs:111-196` 的全部 `frames` 处理完之后才运行；
  - `InitialStateLoaded`、`PinnedThreadsHydrated`、`ThreadSelected`、`RemoteThreadOpened` 本身在 `recovery.rs:186-196` 被允许通过，但其后**同一批 frames** 中的 `StreamTextDelta`/`ReasoningDelta`/`ToolOutputDelta`/`TranscriptItemUpserted`/`RemoteThreadUpdated` delta 仍看到旧隔离标志，被 `pump.rs:178-183` 丢弃。
- 触发路径：Lagged/缺口恢复期间，一次 pump 批次（最多 128 帧/2ms）同时包含 `InitialStateLoaded` 或 `ThreadSelected` 快照事件与其后的实时流式 delta；快照事件在 reduce 中只推入 `EffectRequest`，隔离状态直到批末才解除 → 同批后续 delta 永久丢失；且这些 delta 是在快照响应生成之后由 Core 发出的，快照本身不包含它们，属于真实 token 丢失，违反 §6.3“权威快照之后的事件按序应用”与 60 tok/s 逐字节一致。
- 最小修复：在**应用权威快照帧时同步解除对应隔离状态**（例如在 `apply_sequenced_event` 的 `InitialStateLoaded`/`ThreadSelected`/`RemoteThreadOpened`/`PinnedThreadsHydrated` 分支中立即更新 `recovery` 状态，或按 `snapshot_seq` 水位判断只隔离 `seq <= snapshot_seq` 的增量），不要等到批末 effects；同时补一条“同批 `InitialStateLoaded/ThreadSelected` + 后续 delta 不丢失”的回归单测。

#### P1-R2-2（R1 P1-8 残余）未聚焦选区快捷键仍未接线，`decide_unfocused_selection_key` / `TriggerSelectionAction` 无生产调用点
- 证据：
  - `shell/mod.rs:52-53` 仅 `pub use shortcuts::{UnfocusedSelectionKey, decide_unfocused_selection_key}` 再导出；
  - `shell/mod.rs:337-558` 的 `install_workbench_window_shortcuts` 绑定了 Esc/全局/标签页/F6，但**没有** `Ctrl+C` / `Q` / `A` / `B` 的 `on_key_with` 绑定；
  - `bridge/dispatch.rs:555-557` `UiIntent::TriggerSelectionAction(_)` 仅转发给 `intent_handlers`，全仓无任何构造 `TriggerSelectionAction` 的调用点；`shell/shortcuts.rs:217-268` 的判定函数仅单测调用。
- 影响：R1 P1-8 明确列为“全部快捷键”接线缺口之一；当前未聚焦选区快速动作（复制/引用/批注/送 `/btw`）在真实窗口中完全不可触发，Stage 2 `207` 若不回改 `shell/mod.rs` 无法补齐窗口级键绑定（`install` 阶段无 `WindowRef` 上下文）。
- 最小修复：在 `install_workbench_window_shortcuts` 中为 `mod+c`、`q`、`a`、`b` 绑定判定逻辑（使用 `decide_unfocused_selection_key` 与 `OverlayFlags::to_blocking_modal_state()`），触发 `UiIntent::TriggerSelectionAction(...)`；并补绑定单测或可测试的纯映射函数。

---

### 4. P2 Notes（非阻塞）

- **P2-1 退出 250ms 等待与 `main.rs` 兜底 `shutdown_core` 竞争**：`dispatch.rs:258-271` 后台线程先 sleep 250ms 再 `request_shutdown`/`shutdown_core`；但 `begin_graceful_quit(..., true)` 同步调用 `desktop::quit()`（`dispatch.rs:274-276`），`run_app` 返回后 `main.rs:90` 立即 `shutdown_core()`，通常由主线程先完成 `shutdown_sync`，后台线程的 250ms 等待被绕过。虽然 `SaveDraft` 已在 `quit` 前同步 `try_send` 且 FIFO 通常先于 `Shutdown` 处理，但“等待必要保存结果 ≤250ms”的实际语义未严格成立；建议主线程兜底前等待退出线程/信号量，或仅在后台线程完成后再 `quit`。
- **P2-2 `InvokeToastAction` 重试未重新 arm 定时器**：`dispatch.rs:694-696` 直接调用 `retry_backpressured_commands`，若仍 Backpressure，`pending_backpressure` 非空但 `backpressure_retry_hook` 未被再次触发；仅依赖下一次 pump turn 或新事件（`pump.rs:699-704`）。建议 `retry_backpressured_with` 结束后若非空则调用 `backpressure_retry_hook`。
- **P2-3 `EventObserverRegistry` 收不到流式 delta 事件**：`pump.rs:274-413` 对 `StreamTextDelta`/`ReasoningDelta`/`ToolOutputDelta`/`RemoteThreadUpdated` 三类 delta 直接走 coalescer，不调用 `reduce`，因此 `reducer.rs:164,1367-1369` 的 `NotifyObservers` 不会触发；`EventObserverRegistry` 实际只观察非流式事件。Stage 2 若需监听原始流式 delta 会受限于 205 父文件；建议在 `commit_*_flushes` 或 `poll_tail_flush` 中为合并后的 delta 补发观察通知，或在契约文档明确仅非流式事件。
- **P2-4 少数瞬态载荷未进 `TransientPayloads`**：`reducer.rs:1182-1185` `RemoteDelegationsReconciled { host_id, updated }` 载荷丢弃；`reducer.rs:1260-1267` `LocalSessionsImported(outcome)` 只应用 `workspaces`/`imported_threads`，`imported_count/skipped_duplicate_count/failed_count/errors` 未保留。Stage 2 仍可通过 `EventObserverRegistry` 观察原始事件自存，但若直接读 `TransientPayloads` 会缺失。
- **P2-5 会话标签页新开未持久化**：`reducer.rs:253-254,280-281,962-963` 调用 `session_tabs.open_tab(pref_key)` 前只 `sync_preferences_from_authoritative`，未调用 `open_session_tab_preference` 写回权威偏好；重启或下一次 `InitialStateLoaded` 可能丢失新开标签页。`reducer.rs:197` `reconcile_with_store` 以已加载 `store.threads` 裁剪仍可能误删未加载页的 pinned tab。
- **P2-6 指针拖拽分隔条的状态捕获脆弱**：`shell/splitter.rs:163-196` 每次 render 创建新的 `drag_origin_x` Cell，`on_drag_delta` 闭包捕获 render 时的 `cur_w/start_w/content_w`（`shell/layout.rs:290-303,325-345,370-390`）；信号更新触发 dynamic 重渲染后，拖拽起点或基准宽度可能重置/重复应用。建议将 press 起始宽度存入与元素生命周期一致的 `Rc<Cell<Option<f32>>>`，move 时按 `start_width ± total_dx` 计算。
- **P2-7 快捷键/清理注册随窗口重挂重复风险**：`shell/mod.rs:256-262,299-303` 在窗口 `content` 闭包内调用 `install_*_window_shortcuts`；后台模式关闭再重开会重新执行 content。若 NSH 窗口关闭未彻底释放旧 `on_key_with` owner，可能累积重复绑定；建议确认 owner 生命周期或改在稳定 owner 下注册一次。
- **P2-8 `DismissOverlay(ResponsiveDrawer)` 持 `overlays` 借用期间 set 信号**：`dispatch.rs:451-492` 在 `ui.overlays.borrow_mut()` 作用域内执行 `ui.signals.right_panel_open.set(false)`（非 batch），同步触发 reactive effects；当前 `render_workbench_shell` 不借用 overlays，暂未复现 panic，但属于潜在 `RefCell` 重入风险，建议先释放 `overlays` 借用再 set 信号。
- **P2-9 `LocalStreamCoalescer`/`RemoteStreamBatchState` 的 `NeedsPageReload` 后水位**：`pump.rs:461-463,492-494` 不推进 `last_applied`，但后续非 delta 事件 `mark_applied(seq)` 会越过该 seq，水位语义仍非严格连续；若 217 以 `last_applied` 判定完整交付需注意。
- **P2-10 恢复代际在批内交叉的边界**：`pump.rs:210` `active_gen` 在整批帧处理后才取值；若同批内先 `InitialStateLoaded`（旧代）后 `Lagged`（新代），旧快照 effect 会用新代校验并通过。极端时序下可能误推进；建议 effect 携带事件发生时的 generation 或拆批处理。
- **P2-11 测试覆盖**：`p1_1` 仅测信号翻转，未验证真实 `Window::open` 重挂；`p1_5` 未验证后台线程/草稿/托盘；`p1_4` 未覆盖“同批快照+delta”和“再次 Lagged”；`p1_8` 未覆盖未聚焦选区键与观察者流式 delta；§6.6 仍缺 120s 60 tok/s、容量 1/2 故障注入、双窗 50 次开关、静止 30s 零 RAF 等实机/基准验证。

---

### 5. Stage-2 Readiness & §6.1–§6.6 复核结论

- **§6.1 / §6.2**：单订阅先于启动命令、零空闲 `recv_async().await`、128 帧/2ms、FIFO overflow、单尾部 timer 无 `RefMut` 跨 await、本地 16/256 与远程 16/4096 隔离、非流事件先 flush、单批 `commit_dirty` 均保持；R2 修复了 P1-2/P1-3。但 **P1-R2-1** 使恢复期间同批快照后的 delta 丢失，60 tok/s 恢复场景仍不满足逐字节一致。
- **§6.3**：Lagged 前缀 flush、`ack_resync` 先于恢复命令、overflow 保留、post-lag 基线、单飞恢复顺序、草稿版本保护、Backpressure 有界重试均已落地；仍受 **P1-R2-1** 与 P2-1/P2-2/P2-10 影响。
- **§6.4**：`workbench_open` 双向绑定修复后台恢复（P1-1）；Signal Store 保持细粒度；RowSlot 改为惰性创建并在归档/关闭时 `dispose_thread`；双窗标题与 Settings Esc/`mod+w` 补齐；`UpdatePreferences` 权威源闭环（P1-7）。剩余 P2-1/5/6/7/8。
- **§6.5**：11 个 `features/<domain>/mod.rs`、全部插槽 port、`DraggedThreadRef`、`TableViewportHook`、`GhostPresentHook`、`EventObserverRegistry`、`IntentHandlerRegistry`、`pending_reveal_annotation` 与主要瞬态载荷均已提供；Stage 2 可通过 observer/自定义 handler 扩展，不再普遍需要改父文件。**但 P1-R2-2（未聚焦选区快捷键）与 P2-3/P2-4 仍是 Stage 2 完整性缺口**。
- **§6.6**：R2 新增 9 个专项回归单测（p1_1~p1_8 + Esc 18 层映射），覆盖显著增强；但上述 P1-R2-1 属真实数据丢失回归，且 §6.6 的 120s/故障注入/双窗/静止零重绘门槛仍未由本轮代码或测试完全覆盖。

**最终裁决：`request_changes`**。需至少修复 **P1-R2-1**（同批快照后 delta 不得被隔离丢弃）与 **P1-R2-2**（补齐未聚焦选区快捷键接线）并补对应回归单测后，再进入 Round 3 复核。
