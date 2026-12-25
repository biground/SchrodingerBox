## Round 3 最终裁决：**`approve_with_notes`**

本次仍以**独立只读审查员 R-205** 身份复核：未修改任何文件、未提交、未运行 cargo/编译命令；主监督提供的 `rustfmt --check`、`57 passed`、`cargo check` 结果作为背景实证，本次只做源码级独立核查。

---

### 1. 核验精确 SHA 与范围

- 分支：`wo/205-bridge-layout-shell`
- **核验 HEAD SHA：`19b4d8173809621c9dfd3d0c1195a84d3fa5003f`**（worktree `git rev-parse HEAD` 一致）
- R2 SHA：`4a500155797e58ed636a2c502c6be1876c257b61`
- 基准 SHA：`50b7673d6e873ed95d6221ce98765ef4e77fb73c`
- 冻结 Diff：`.workorders/205/REVIEW_DIFF_R3.patch`（与 worktree HEAD 一致：`pump.rs` 896 行、`shell/mod.rs` 714 行、`dispatch.rs` 935 行、`reducer.rs` 1419 行、`store/mod.rs` 478 行、`bridge/mod.rs` 1383 行）
- R3 增量：`4a50015..19b4d817` 共 6 文件（`bridge/{dispatch,mod,pump,reducer}.rs`、`store/mod.rs`、`shell/mod.rs`），+482/-55
- 白名单：全量 39 个变更文件仍全部位于 `crates/app-nsh/src/{bridge,store,contracts,shell,features,lib.rs,main.rs,runtime.rs}`；未修改 `crates/core/**`、`crates/app/**`、`third_party/**`、`Cargo.toml`/`Cargo.lock`。

---

### 2. R2 遗留项复核结果

| R2 项 | Round 3 状态 | 证据 |
|---|---|---|
| **P1-R2-1** 同批快照后 delta 误隔离 | **闭环** | `bridge/pump.rs:404-460` 在 `reduce` 后**当帧同步**推进 `self.recovery`：`InitialStateLoaded → on_initial_state_loaded`、`PinnedThreadsHydrated → on_pinned_threads_hydrated`、`ThreadSelected/RemoteThreadOpened → on_active_thread_reloaded`；不再等批末 effects。`bridge/mod.rs:1140-1277` 新单测验证同批 `InitialStateLoaded → ThreadSelected → StreamTextDelta/ReasoningDelta` 不被隔离且文本/推理均保留、`isolated_during_recovery == 0`、`last_applied == 14`。 |
| **P2-10** 同批旧快照 + 新 `Lagged` 跨代错配 | **基本闭环（残留 P2 见下）** | `pump.rs:434-435` 使用当前帧处理时的 `frame_gen = self.recovery.current_generation()`；`bridge/mod.rs:1263-1277` 验证 `[InitialStateLoaded(gen2) → Lagged(gen3)]` 最终停在 `AwaitingInitialState { generation: 3, missed_from_seq: Some(21) }`，旧快照不再推进新代。残留 P2-3：旧代已推入 `outcome.commands` 的恢复命令仍会在新代 `post_ack_commands` 之后被派发。 |
| **P1-R2-2** 未聚焦选区快捷键 `mod+c/q/a/b` | **闭环** | `shell/mod.rs:64-93` 新增 `intent_for_unfocused_selection_key` / `resolve_unfocused_selection_intent`；`shell/mod.rs:570-588` 绑定 `mod+c`、`q`、`a`、`b`，带 IME/输入焦点/无选区/阻断弹层 guard；`dispatch.rs:565-567` `TriggerSelectionAction` 路由已存在；`shell/mod.rs:649-712` 单测覆盖四键与四类 guard。 |
| **P2-2** `retry_backpressured_commands` 后未重新 arm timer | **闭环** | `dispatch.rs:210-218` 在 `retry_backpressured_with` 末尾若仍有 `pending_backpressure` 且未 closing，则调用 `backpressure_retry_hook`；`bridge/mod.rs:1281-1320` 单测验证 hook 命中 1 次。 |
| **P2-4** `LocalSessionsImported` / `RemoteDelegationsReconciled` 瞬态载荷未保留 | **闭环** | `store/mod.rs:94-124` 新增 `LocalSessionsImportSummary` / `RemoteDelegationsReconciledSnapshot` 并加入 `TransientPayloads`；`reducer.rs:1164-1172,1246-1265` 保存并置 `dirty.transient`；`bridge/mod.rs:1321-1356` 单测断言计数字段与 `errors` 保留。 |
| **P2-8** `DismissOverlay(ResponsiveDrawer)` 持 `overlays` 借用期间 set 信号 | **闭环** | `dispatch.rs:458-470` 将 `ResponsiveDrawer` 分支移出 `ui.overlays.borrow_mut()` 作用域，先 `layout.borrow_mut()` 再 `right_panel_open.set(false)`；其余分支不再在借用内 set 信号；`bridge/mod.rs:1357-1377` 用 reactive effect 重入读取 `overlays.borrow()` 验证不 panic。 |

---

### 3. P0 / P1 Findings

**P0：无。**

**P1：无。** R2 剩余的 2 项 P1 均已闭环，R3 增量未引入新的 P0/P1；`pump.rs` 帧内恢复推进未发现 `RefCell` 重入、借用跨 await 或 60 tok/s 主路径数据丢失回归。

---

### 4. P2 Notes（非阻塞改进项）

- **P2-1 退出 250ms 等待与 `main.rs` 兜底仍存在竞争**（R2 遗留，非 R3 范围）：`dispatch.rs:258-276` 后台线程 sleep 250ms 后 `request_shutdown`/`shutdown_core`，但 `begin_graceful_quit(..., true)` 同步 `desktop::quit()`，`main.rs:90` 在 `run_app` 返回后立即 `shutdown_core()`，通常主线程先完成 `shutdown_sync`，后台 250ms 等待被绕过。`SaveDraft` 已在 quit 前同步入队，FIFO 下通常仍先于 `Shutdown` 处理，但“等待保存结果 ≤250ms”未严格成立；建议主线程兜底前等待退出线程/信号量。
- **P2-2 `retry_backpressured_with` 与 hook 的调用边界**：`dispatch.rs:210-218` 在 hook 内再次调用 `arm_backpressure_retry_if_needed` 时依赖 `retry_task.is_some()` 短路，当前安全；但若未来 timer 实现变更，需防止重入重复 spawn。
- **P2-3 恢复期“旧代恢复命令”未随新代/用户切换取消**：`pump.rs:434-460` 当帧 `on_initial_state_loaded` 可能将 `SelectThread/OpenRemoteThread/HydratePinnedThreads` 推入 `outcome.commands`；若同批后续出现 `Lagged`（新代）或用户已切到其他线程，`outcome.commands` 仍会在新代 `post_ack_commands` 之后被派发（`pump.rs:689-697`）。`bridge/mod.rs:1263-1277` 仅断言 stage，未断言 `outcome.commands` 为空/同代。另 `recovery.rs:272-298` 在 `AwaitingInitialState` 期间不更新 `pending_local_thread/remote_thread`，若用户在 InitialStateLoaded 前切换线程，恢复仍按 Lagged 时捕获的旧目标发 `SelectThread`，可能把新选择切回旧线程。建议：恢复命令携带 generation 并在派发前校验；`ThreadSelected/RemoteThreadOpened` 在 `AwaitingInitialState/AwaitingPinnedHydration` 阶段同步刷新 pending 目标。
- **P2-4 `EventObserverRegistry` 仍观察不到流式 delta**：`pump.rs:253-392` 对 `StreamTextDelta/ReasoningDelta/ToolOutputDelta/RemoteThreadUpdated` delta 直接走 coalescer，不调用 `reduce`，故 `reducer.rs:164,1367-1369` 的 `NotifyObservers` 不触发；非流式事件观察完整。若 Stage 2 需要原始流式 delta 观察，需在 `commit_*_flushes`/`poll_tail_flush` 补发或文档明确仅非流式。
- **P2-5 未聚焦选区裸键 `q/a/b` 的按键消费**：`shell/mod.rs:574-588` 使用 `KeyOptions::default()`（`pass_through=false`），虽 `when=Auto` 会把文本输入中的 `q/a/b` 放行，但在无文本输入且 `resolve_unfocused_selection_intent` 返回 `None`（无选区/被 guard 拦截）时仍会消费该键；若未来菜单/灯箱等使用裸 `q/a/b` 可能被吞。建议条件绑定或 `pass_through(true)` 并在匹配时显式消费。
- **P2-6 指针拖拽分隔条的 render 期捕获仍脆弱**（R2 遗留）：`shell/splitter.rs:163-196` 每次 render 创建新 `drag_origin_x` Cell，`layout.rs` 闭包捕获 render 时 `cur_w/start_w/content_w`；信号更新触发 dynamic 重渲染后起点或基准可能重置/重复应用。建议 press 起始宽度存入稳定 `Rc<Cell<Option<f32>>>`，move 时按总 `dx` 从起始宽度计算。
- **P2-7 会话标签页新开未持久化**（R2 遗留）：`reducer.rs:253-254,280-281,962-963` `open_tab` 前仅同步权威偏好，未调用 `open_session_tab_preference` 写回；重启或下一次 `InitialStateLoaded` 可能丢失新开标签。
- **P2-8 窗口重挂重复注册快捷键风险**（R2 遗留）：`shell/mod.rs:299-303,256-262` 在窗口 `content` 闭包内调用 `install_*_window_shortcuts`；后台关闭重开可能重复注册，需确认旧窗口 owner 清理语义。
- **P2-9 测试覆盖仍缺 §6.6 实机/长跑门槛**：R3 新增 3 个单测（共 57 passed 由主监督验证）覆盖本轮修复；但仍未覆盖 120s 60 tok/s、容量 1/2 故障注入、再次 Lagged 命令序列、双窗 50 次开关、静止 30s 零 RAF/零重绘等 §6.6 场景。

---

### 5. Stage-2 Readiness & §6.1–§6.6 评估

- **§6.1 / §6.2**：单订阅先于启动命令、零空闲 `recv_async().await`、128 帧/2ms、FIFO overflow、单尾部 timer、无 `RefMut` 跨 await、本地 16/256 与远程 16/4096 隔离、非流事件先 flush、单批 `commit_dirty` 保持；R3 帧内恢复推进修复了同批快照后 delta 丢失，60 tok/s 正常与恢复主路径一致。
- **§6.3**：Lagged 前缀 flush、`ack_resync` 先于恢复命令、overflow 保留、post-lag 基线、单飞恢复、草稿版本保护、Backpressure 有界重试、generation 校验均已落地；残留 P2-1/P2-3 为边界时序与旧代命令取消问题，未发现新的数据丢失 P1。
- **§6.4**：`workbench_open` 双窗恢复、Signal Store 细粒度、RowSlot 惰性创建/归档回收、Settings 标题与 Esc/`mod+w`、权威偏好同步均闭环；P2-1/P2-6/P2-7/P2-8 为非阻塞改进。
- **§6.5**：11 个 `features/<domain>/mod.rs`、全部 slot ports、`DraggedThreadRef`、`TableViewportHook`、`GhostPresentHook`、`EventObserverRegistry`/`IntentHandlerRegistry`、`pending_reveal_annotation`、全部主要瞬态载荷与全部 shell 快捷键/18 层 Esc 映射均已接线；Stage 2 11 单无需回改 205 父文件即可挂载（流式 delta 观察限制见 P2-4）。
- **§6.6**：主监督报告 57 passed / cargo check / rustfmt 通过；R3 针对 R2 两项 P1 与三项 P2 的回归单测已补齐。§6.6 的 120s/故障注入/双窗/静止零重绘仍需 217 实机基准验证，不构成本轮代码阻塞。

**Round 3 最终裁决：`approve_with_notes`**（建议在 Stage 2 扇出或 217 基准前顺手处理 P2-1、P2-3、P2-4）。
