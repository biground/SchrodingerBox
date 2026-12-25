1. **Conclusion**

**`request_changes`**

本次只读审查未发现 P0；但确认存在多项 **P1**（后台模式下主窗无法从托盘恢复、远程流式增量静默丢失、未驻留线程增量被误记为已应用、§6.3 缺口后的 delta 未按域隔离、退出路径缺少 flush/250ms 草稿保存并在 engine 线程同步阻塞 shutdown、Backpressure 重试函数无调用点、偏好持久化双源不一致、Stage 2 所需事件载荷/快捷键/Esc 绑定缺失）。按任务书“有任一 P0 或 P1 必须 `request_changes`”，裁决为 `request_changes`。

本次审查严格遵守只读纪律：**未修改任何文件、未提交、未运行 cargo/编译命令**。主监督所述 45 passed / cargo check / rustfmt 结果未被本次复核复跑，仅作为背景事实。

---

2. **Checked Scope & SHA**

- 审查分支：`wo/205-bridge-layout-shell`
- 审查精确 SHA：`54fbbc33e708d61811ad61c5247270c6846938a0`（worktree HEAD 已核对一致）
- 基准提交：`50b7673d6e873ed95d6221ce98765ef4e77fb73c`
- 冻结 Diff：`.workorders/205/REVIEW_DIFF.patch`（39 个文件，与 `git diff 50b7673..54fbbc3` 文件集合及关键文件行数一致）
- **白名单核查通过**：变更全部位于
  - `crates/app-nsh/src/bridge/{dispatch,ingress,mod,pump,recovery,reducer,stream}.rs`
  - `crates/app-nsh/src/store/{mod,rows,selectors,signals}.rs`
  - `crates/app-nsh/src/contracts/{drag,intent,mod,ports,viewport}.rs`
  - `crates/app-nsh/src/shell/{esc_stack,layout,mod,overlays,session_tabs,shortcuts,splitter,topbar}.rs`
  - `crates/app-nsh/src/features/{mod.rs,11 个子域 mod.rs}`
  - `crates/app-nsh/src/{lib,main,runtime}.rs`
  - 未修改 `crates/core/**`、`crates/app/**`、`third_party/**`、`Cargo.toml`/`Cargo.lock`；未引入 GPUI/QuickJS 代码（仅注释中出现 GPUI 字样）。
- 已逐文件核查上述全部 39 个文件；重点核查 `bridge/{ingress,pump,stream,recovery,dispatch,reducer}.rs`、`store/{mod,rows,signals,selectors}.rs`、`shell/{mod,layout,esc_stack,shortcuts,session_tabs,splitter,topbar,overlays}.rs`、`contracts/**`、`features/**`、`runtime.rs`、`lib.rs`、`main.rs`。

---

3. **P0 / P1 Findings**

**P0：无。**

### P1-1 后台模式下关闭主窗后无法从托盘恢复（窗口模型未绑定 `.open`）
- 证据：`crates/app-nsh/src/shell/mod.rs:170-211` 的 `workbench_window` 只声明 `.id("workbench")...on_open_change(...)`，**没有 `.open(...)`**；`crates/app-nsh/src/shell/mod.rs:135-143` 的托盘恢复仅对保存的 `WindowRef` 调 `restore()/show()/focus()`；`shell/mod.rs:182-185` 在 `BackgroundHost` 关闭主窗时只置 `main_window_hidden=true` 与 `settings_open=false`。
- 触发路径：NSH `Window::into_element` 对无 `.open` 的窗口使用 `Static(true)`，用户关闭时内部 `closed` 置 true → `is_open=false` → 窗口元素卸载，`cleanup` 将 `early.closed=true`；`WindowRef::command()` 在 `early.closed` 时丢弃后续命令（nsh-core `element/desktop.rs:297-311,768-830`）。因此托盘 `OpenWorkbench`（`bridge/pump.rs:675-684`）恢复的是已失效 ref，主窗永不重开，应用成为只能彻底退出的托盘僵尸。
- 最小修复：为 `workbench` 窗口绑定可回写的 open 状态（如 `Signal<bool>` / `main_window_hidden` 反相），关闭时仅隐藏、托盘恢复时置 open=true 并 focus；同时不要依赖已卸载窗口的 `WindowRef::show()`。

### P1-2 远程流式增量在 scope 未绑定/不匹配时被静默丢弃（且同批 `RemoteThreadOpened` 后的 delta 必丢）
- 证据：`crates/app-nsh/src/bridge/stream.rs:327-339` `RemoteStreamBatchState::push_delta` 在 `delta.is_empty() || !self.matches_scope(host_id, thread_id)` 时直接 `return Vec::new()`；`crates/app-nsh/src/bridge/pump.rs:355-372` 对三类远程 delta 只走该 coalescer，不回落 `reduce`；`crates/app-nsh/src/bridge/pump.rs:213-222` 中 `EffectRequest::RebindRemoteStreamScope` 在**整批 frames 处理完之后**才执行，而 reducer 在 `RemoteThreadOpened` 时才推该 effect（`bridge/reducer.rs:849-852`）。
- 触发路径：同一 pump 批次内先收到 `RemoteThreadOpened` 后紧跟 `RemoteThreadUpdated::StreamTextDelta/ReasoningDelta/ToolOutputDelta`，或任何 scope 未绑定的远程增量 → `push_delta` 返回空，既不 `reduce` 也不 `dirty`；但 `pump.rs:152-155` 已把该 seq 计入 `received/accepted`，且不 `mark_applied`，形成“已受理但静默丢失、指标不可见”的远程 token 丢失，违反 60 tok/s 逐字节一致与 §6.2 远程 16ms/4096B 隔离要求。
- 最小修复：在 `apply_sequenced_event` 进入远程 delta 分支前先按 `(host_id, thread_id)` 惰性绑定/切换 scope（或在同批 reduce 时立即执行 `RebindRemoteStreamScope`），scope 不匹配时走显式兜底路径/记录丢帧而不是静默返回空；并让未消费 seq 不进入 `committed_chunks`/`last_applied`。

### P1-3 本地/远程 flush 对 `None`（非驻留线程/目标不匹配）静默丢弃，却仍标记 `committed_chunks` 与 `last_applied`
- 证据：`crates/app-nsh/src/bridge/reducer.rs:77-80` `apply_local_stream_flush` 的 `None` 分支仅注释“Non-resident thread”，无重取页标记、无 dirty、无错误记录；`crates/app-nsh/src/bridge/pump.rs:390-405` `commit_local_flushes` 与 `pump.rs:433-439,458-...` 无论应用结果如何都 `committed_chunks += 1` 并 `mark_applied(flush.max_seq)`；远程同理 `bridge/reducer.rs:84-96` + `bridge/pump.rs:408-430`。
- 触发路径：流式期间切换到其他会话/线程页未驻留，或 item 不在当前驻留 transcript → 增量文本被丢弃，但 `PumpMetrics.last_applied` 与 `committed_chunks` 前移，违背 §6.2.5“非驻留线程返回 None 时标记需要重取对应页，不能伪造空白会话”和 §6.3“绝不把已经接收当作已经写入”。
- 最小修复：让 `apply_*_stream_flush` 返回应用结果；`None` 时记录待重取线程/页（产生 `EffectRequest` 或 dirty 标记）并**不**推进 `last_applied`（或单独记录 `applied_watermark` 与 `received_watermark`）。

### P1-4 `Lagged`/正向缺口后的 delta 未按域隔离，快照可能覆盖缺口后已应用的新内容；`ack_resync` 后清空已拉取帧
- 证据：`crates/app-nsh/src/bridge/pump.rs:112-149` 处理 `Lagged` 后仅 `begin_resync`，随后 `pump.rs:150-198` 仍照常 `apply_sequenced_event` 应用后续事件；`pump.rs:159-187` 正向缺口同样继续应用；`pump.rs:373-379` 非 delta 直接 reduce；`apply_sequenced_event` 内没有任何 `recovery.is_recovering()` 水位门控；`crates/app-nsh/src/bridge/recovery.rs:176-205` 响应未校验 generation；`pump.rs:564-566` `ack_resync()` 后 `overflow.clear()` 直接丢弃已从 rx 取出的帧。
- 触发路径：Lagged 后、`InitialStateLoaded` 到达前收到某线程 delta → 叠到旧基线；随后快照到达按权威值覆盖 → 该 delta 丢失或短暂显示错状态；同时首个 post-ack 帧还会因 seq 前跳被 `observe_incoming` 误计 `gap`。与 §6.3.3“受影响的域在对应快照到达前不把缺口后的 delta 叠到半截旧基线上，按域记录水位”不符。
- 最小修复：恢复期间按域记录水位/冻结受影响域增量（或先缓存待快照后再重放）；`ack_resync` 后不要直接丢弃可能仍有效的帧，至少保留并在恢复代内按序过滤重复；响应推进校验当前 generation。

### P1-5 退出路径缺少流/草稿 flush 与 250ms 保存等待，并在 engine 线程同步阻塞 `shutdown_sync`
- 证据：`crates/app-nsh/src/bridge/dispatch.rs:377-388` `UiIntent::ExplicitQuit` 直接 `core.request_shutdown()` 后立即 `shutdown_core()`（`runtime.rs:257-278` 调 `core.shutdown_sync()` 等待 worker），随后才 `set_tray(None)` 与 `quit()`；`crates/app-nsh/src/shell/mod.rs:150-157` `on_app_quit` 同步执行 `dispose_dynamic_rows()`、`set_tray(None)`、`shutdown_core()` 后返回 `async {}`；`shell/mod.rs:186-189` 普通关闭主窗同样在窗口回调里同步 `shutdown_core()` 后 `quit()`；全仓无 `250ms` 草稿 flush 或流泵 drain 等待逻辑。
- 违背 §6.4：“最终退出先封新命令，flush 流与 250 ms 草稿，等待必要保存结果，撤托盘，调用 `request_shutdown`，由应用生命周期的非 engine 阻塞路径兜底 `shutdown_sync` 一次并回收订阅；`on_app_quit` 有超时，不可把全部持久化和 join 留到最后一个回调”。
- 最小修复：退出前停止接收新命令、同步/限时 flush `PumpDriver` 流并提交待保存草稿（含 250ms 上限等待）、撤托盘、`request_shutdown`；把 `shutdown_sync` 移到非 engine 阻塞兜底路径并保证幂等；`on_app_quit` 只做限时清理，不阻塞 engine。

### P1-6 Backpressure 载荷虽保留但 `retry_backpressured_commands` 无任何调用点
- 证据：`crates/app-nsh/src/bridge/dispatch.rs:33-63` 在 Backpressure 时保存命令并显示去重 Toast；`dispatch.rs:68-99` 实现 `retry_backpressured_commands`；但全仓仅 `bridge/mod.rs:18` 做了 `pub use`，**没有任何调用点**（无定时重试、无后续发送前重试）。
- 触发路径：Core 命令队列满（容量 256）→ 载荷永久滞留 `UiStore::pending_backpressure`，幂等加载与可写命令都不会再发送，违背 §6.3.4“幂等加载按一次性延迟有界重试，可写动作只对确认未入队者按序重试”。
- 最小修复：在命令泵空闲/下一批处理/一次性延迟 timer 中调用 `retry_backpressured_commands`，并对幂等加载与可写动作分别限定重试策略与次数。

### P1-7 `UiIntent::UpdatePreferences` 只写本地 Signal，不落盘也不更新全局偏好状态；粒度 setter 反之不更新 Signal
- 证据：`crates/app-nsh/src/bridge/dispatch.rs:340-356` 仅 `ui.preferences.set(next_prefs.clone())` + 同步 `session_tabs` + 下发 `SetWatchdogConfig`，未调用 `theme/preferences.rs:2023-2050 update_ui_preferences`/`1810 persist_ui_preferences_to_path`，未同步 `UI_PREFS_STATE`；而 `set_sidebar_width_preference`/`set_main_content_width_preference`/`open_session_tab_preference`/`set_session_tab_active_preference` 等（`theme/preferences.rs:2230-2330`）只落盘/改全局状态，不更新 `UiStore.preferences` Signal；`bridge/reducer.rs:143-152` 在 `InitialStateLoaded` 时用 `ui.preferences.get_untracked()` 快照回写 `session_tabs`，会覆盖粒度 setter 的持久化结果。
- 触发路径：Settings 页（Stage 2 214）走 `UpdatePreferences` 保存后，重启或 `current_ui_preferences()` 读不到；或标签页切换后触发 `InitialStateLoaded`，内存 tabs 回退到启动时快照。违背 §6.4 “Settings 连续开关 50 次，偏好双向一致”。
- 最小修复：在 `UpdatePreferences` 中调用 `update_ui_preferences` 持久化并同步全局状态/主题；统一由同一处同时更新 Signal、全局状态与磁盘，reducer 读取当前权威偏好而非陈旧 Signal 快照。

### P1-8 Stage 2 零冲突插槽存在硬缺口：事件载荷被丢弃、`RevealAnnotation` 丢弃载荷、无意图处理器注册口、快捷键/Esc 大量空挂载
- 证据（事件载荷丢弃，仅置 dirty）：
  - `bridge/reducer.rs:738-746` `PairingCodeGenerated(_)` / `PermissionedPairingCodeGenerated` / `PeerInviteCancelled` / `PeerGrantUpdated` / `PeerGrantRevoked` / `PeerGrantsLoaded` 全部丢弃（Stage 2 215 Peers/QR 无法读取）；
  - `bridge/reducer.rs:971-974` `RemoteWorkspaceDirLoaded` / `RemoteWorkspaceFileLoaded` 丢弃（211 远程文件浏览器无法读取）；
  - `bridge/reducer.rs:1056-1058` `ThreadDescendantCount` 丢弃（206 委派树无法读取）；
  - `bridge/reducer.rs:1092-1094` `LocalSessionsScanned(_)` 丢弃（213 导入弹窗无法展示扫描摘要）；
  - `bridge/reducer.rs:1161-1163` `NextPromptsReady` / `PredictionTailPending` 丢弃（208 灰字预测无法接收候选/尾部状态）。
  - `bridge/dispatch.rs:320-322` `UiIntent::RevealAnnotation { .. }` 丢弃 `thread_id/item_id/annotation_id`，仅 `dirty.workspace = true`（210 无法实现 RevealRequest，且不能改 205 父文件）。
  - `contracts/ports.rs:236-255` `FeatureCtx` 只有 `store/emit/ports/window_scope`，没有任务书 §6.5 要求的 `install` 可选回执/意图处理器注册机制；Stage 2 需要新增的关闭菜单/模态/编辑草稿等意图也不在 `contracts/intent.rs`，必须回改 `dispatch.rs`/`intent.rs`。
- 证据（Shell 实际绑定与声明的 18/11/12 不一致）：
  - `shell/mod.rs:244-327` 只注册了 `mod+,`、`mod+k`、`mod+n`、`escape` 4 个键；
  - `shell/shortcuts.rs:52-115` 定义的 `Ctrl+Shift+N`（OpenNewThreadMenu）、`Ctrl+O`（OpenLocalWorkspace）无绑定；`shortcuts.rs:128-167` `decide_session_tab_shortcut`（`Ctrl+Tab`/`Ctrl+Shift+Tab`/`Ctrl+1..9`/`Ctrl+Shift+T`）、`shortcuts.rs:174-230` F6/Shift+F6 区域循环、`shortcuts.rs:236-268` 未聚焦选区快捷键均无任何生产调用点；`shell/session_tabs.rs:153-210` 的 `cycle_tab`/`jump_to_shortcut`/`step_child_dropdown`/`dismiss_menu` 只在单测被调用；
  - `shell/mod.rs:318-325` Esc 的 18 层动作只处理 `CloseCommandPalette`/`CloseResponsiveDrawer`/`DismissToast`，其余 14 个可执行层（菜单、确认弹窗、批注 popover、清除选区等）落入 `_ => {}`，且没有对应 `UiIntent` 可派发，Stage 2 无法在不改 `shell/mod.rs` 的情况下补齐。
- 结论：与任务书“确保 Stage 2 11 单无需回改 205 父文件”“无空接线或死代码假挂载”直接冲突。
- 最小修复：在 205 的 `UiStore`/信号中保存上述瞬态载荷（或提供通用事件/端口订阅口与 `FeatureCtx` 处理器注册表）；补齐 `RevealAnnotation` 载荷路由与菜单/模态关闭意图；在 `shell/mod.rs` 绑定全部全局/标签页/F6/未聚焦快捷键并让 18 层 Esc 动作有完整 dispatch 映射（或明确将对应层以 port/回调交由 Stage 2 注册）。

---

4. **P2 Notes**

- **行级 owner 生命周期与泄漏**：`store/rows.rs:138-156` `sync_thread_keys` 对 `next_keys` 中每一行都立即 `ensure_slot`（`rows.rs:86-100` 每行 `create_root`），与 §6.4“不得为未访问的历史行永久建信号”不符；`dispose_thread` 仅单测调用（`rows.rs:268`），`ThreadArchived`/`ThreadUnarchived`（`reducer.rs:1059-1082`）与 `RemoteThreadClosed`（`reducer.rs:936-944`）未标 `thread_list_rebuilds`，被归档/关闭线程的 `RowSlot` 与 `thread_keys` owner 会滞留到 `dispose_all()`。
- **分隔条防误触与拖拽**：`shell/layout.rs:269` 侧栏分隔条 `sidebar_width - 4`、`layout.rs:297` 右栏分隔条 `right_panel_width - 4` 均为跨界 4 DIP，右栏命中带会覆盖主区最右 4 DIP（正文滚动条/Rail），与“外移防误触”目标有偏差；`shell/splitter.rs:186-207` 仅实现键盘步进与双击重置，没有指针拖拽调整宽度。
- **Toast 动作硬编码**：`shell/overlays.rs:47-55` 任意带 action 的 Toast 点击都派发 `ReopenClosedTab`，未来其他撤销类 Toast 会误触发重开标签页；应把动作意图/动作 ID 存进 `ToastController` 条目。
- **会话标签页联动缺口**：`reducer.rs:206-234` `ThreadSelected` 不调用 `session_tabs.open_tab`；`shell/session_tabs.rs:56-89` `reconcile_with_store` 以当前已加载 `store.threads` 页裁剪 tabs（未加载页/非首页 pinned tab 可能被误删），且调用方 `reducer.rs:145-151` 忽略其返回值；`bridge/dispatch.rs:265-276` 关闭活动标签页后只改偏好不切换当前线程。
- **Settings 窗口细节**：`shell/mod.rs:216-217` 设置窗口标题仅按初始 section 计算一次，切页后不更新；设置窗口未绑定 Esc 关闭；`shell/layout.rs:80` `controls_slot` 恒为 `SystemTitlebar`，与 Custom 自绘控制不一致。
- **冷启动自动开右栏与诊断信号未接线**：`shell/layout.rs:120-131 should_auto_open_right_on_cold_start` 仅单测调用，`store/mod.rs:246 cold_start_auto_open_checked` 从未读写；`store/signals.rs:140 update_pill_label` 从未被赋值；`pump.rs:402,427` `presented_at: None` 且 `contracts/viewport.rs` 无“可见帧已呈现”回填 API，217 无法从采样中测得 p95/p99 可见延迟。
- **启动阶段超时/错误兜底缺失**：`runtime.rs:176-188 install_bootstrap` 立即订阅但无 §6.2.1 要求的“等待首个快照或错误 + 一次性超时 + `is_running` 核对/重取快照”逻辑；`render_app_root` 在 `InitialStateLoaded` 前只显示空 store。
- **托盘/后台模式同步**：`bridge/dispatch.rs:357-376 ToggleBackgroundMode` 与 `bridge/reducer.rs` `BackgroundHostModeChanged` 不调用 `sync_nsh_tray`，从 Settings/UI 切换后台模式时托盘 tooltip 与 1002 菜单文案会过期（仅托盘泵路径 `pump.rs:685-694` 同步）。
- **恢复协调器可能卡死**：`bridge/recovery.rs:215-245` 在 `AwaitingActiveThreadReload` 时若恢复期间活动线程被切到其他线程，`on_active_thread_reloaded` 不匹配目标则永不回 Idle，后续正向缺口因 `is_recovering()==true` 不再触发 resync（`pump.rs:163`）。
- **空 delta 不推进 applied 水位**：`bridge/stream.rs:310-312`（本地）/`stream.rs:337-339`（远程）空 delta 直接返回，`pump.rs` 不 `mark_applied` 该 seq；若连续空 delta 或仅空 delta，`metrics.last_applied` 滞后。
- **scope 重建静默丢弃缓冲**：`bridge/stream.rs:284-298` `bind_scope`/`clear` 调用 `let _ = self.batcher.flush_now()` 丢弃已缓冲文本；当前依赖调用前已 `flush_all_streams`，但属于脆弱隐式前提。
- **重渲染/重复注册风险**：`shell/mod.rs:124-157` `install_all`、`spawn_tray_pump`、`on_app_quit`、`cleanup` 均在 `render_app_root` 内注册；若根组件因任何未来信号读取被追踪而重渲染，会重复创建托盘通道/退出监听。
- **测试覆盖**：`bridge/mod.rs:236-244` 同步参考路径丢弃 `effects` 且不调用 `commit_dirty`，未校验副作用次数与局部性；60 tok/s 用例未覆盖远程流、容量 1/2 故障注入、双窗 50 次开关与 120s 长跑；`PumpDriver::now_ms()` 真实时钟与测试传入 `now_ms` 的语义分离，后续接入 live 计时需注意一致性。
- **模态/抽屉点击冒泡**：`shell/layout.rs:213-238` 抽屉背景 `on_press` 与 `features/commands/mod.rs:36-42` 命令面板背景 `on_press` 未见内部内容阻止冒泡，按 NSH 事件冒泡语义点击面板内部可能误关闭（建议在面板主体阻止 press 传播或仅背景层可关闭）。
- **`handle_intent` 通知非单 batch**：`bridge/dispatch.rs` 多个分支先 `signals.set(...)`（`OpenRightRoute`/`ToggleSidebar`/`OpenSettings`/`ToggleBackgroundMode` 等）再 `commit_dirty`，与 §6.2.6“释放模型借用后 `batch(|| publish(dirty))` 一次通知”不完全一致（当前未发现 RefCell 重入 panic，但存在两次通知与同步 effect 重入窗口）。
- **`OpenSettings` 乐观状态**：`bridge/dispatch.rs` `UiIntent::OpenSettings` 在 `SpawnWindow/FocusAndSwitch/CoalescedInFlight` 后立即 `finish_open(true, true)`，窗口实际创建失败时 `has_window` 可能保持 true 直至 `on_open_change`。

---

5. **Stage-2 Readiness & Parity Assessment against 200 Memo (§6.1–§6.6)**

| 条目 | 结论 | 说明与证据 |
|---|---|---|
| §6.1 单 CoreRuntime / 单显式订阅 / 单 engine 写入者 / 双窗 | **部分通过，有阻塞缺陷** | `runtime.rs:160-181` 设 `primary_subscription=false` 并在 `install_bootstrap` 即建唯一 `CoreIngress::subscribe`；全仓仅 `ingress.rs:28/35` 调 `subscribe_events`，Settings/切会话不重复订阅；`UiStore` 单例 `provide_context` 双窗共享（`shell/mod.rs:103-110,238-241`）。但主窗无 `.open` 导致后台模式无法恢复（P1-1），退出路径违反 §6.4（P1-5）。 |
| §6.2 启动顺序 / 零空闲轮询 / 128帧·2ms / 尾部 timer / 有序归约 / 合并隔离 / 单次发布 | **大体通过，有 P1 缺口** | `ingress.rs:66-92` 命令序列为 SetWatchdogConfig→(StopPeerServer)→LoadInitialState→HydratePinnedThreads，且订阅先于命令（`runtime.rs:180` → `shell/mod.rs:112` `install_core_pump`）；`pump.rs:522-530` 空时严格 `recv_async().await`，`pump.rs:532-554` 128/2ms 预算并把余帧留本地 FIFO，`pump.rs:575-657` 单次尾部 timer、generation 校验、无 `RefMut` 跨 `.await`；`stream.rs` 本地 16/256、远程 16/4096，kind 隔离，非 delta 先 `flush_all_streams`（`pump.rs:373-379`）；`store/mod.rs:305-357` 先释放模型借用再 `batch` 发布。缺口：远程 scope 静默丢 delta（P1-2）、`None` 应用结果误记 applied（P1-3）、恢复期未按域门控（P1-4）、无启动超时/错误兜底（P2）。 |
| §6.3 溢出 / 恢复 / Backpressure | **部分通过，有阻塞缺陷** | `recovery.rs:70-105` 有正向跳号检测与 received/applied 双水位；`pump.rs:112-149` Lagged 先 flush 前缀再 `begin_resync`；`pump.rs:563-569` 先 `rx.ack_resync()` 再发 post-ack 命令；单飞顺序 `LoadInitialState → HydratePinnedThreads → SelectThread/OpenRemoteThread`（`recovery.rs:160-214`）；草稿新版本由 core `hydrate_draft_from_db` 的 `payload.version >= existing_version` 保护（单测覆盖）。缺口：缺口后 delta 未隔离（P1-4）、`retry_backpressured_commands` 无调用点（P1-6）、非驻留线程未标重取（P1-3）、恢复响应未校验 generation（P2）。 |
| §6.4 细粒度 Signal Store / 行级 RowSlot / 双窗模型 v2 / 退出与偏好 | **部分通过，有阻塞缺陷** | 无整份 `WorkbenchStore` 入单一 Signal；`DomainSignals` 按域拆 `rev`（`store/signals.rs:51-152`），selector 仅读最小域（`selectors.rs`）；`RowSlot` 由 `create_root` 建独立 owner 并在 stale/dispose 时 `owner.dispose()`（`rows.rs:86-100,138-174`），`commit_dirty` 在 `batch` 内发布且借用已释放（`store/mod.rs:305-357`），未发现 `RefCell` 重入 panic；双窗 `id("workbench")` + `id("settings").kind(Normal).modal(false).open(settings_open)`（`shell/mod.rs:170-236`），关闭 Settings 仅置 `settings_open=false`/`on_closed()`；后台模式 `QuitMode::Explicit`（`window/mod.rs:63-67` + `shell/mod.rs:127`）。缺口：主窗无法重开（P1-1）、退出无 flush/250ms 且 engine 线程阻塞 shutdown（P1-5）、偏好双源不一致（P1-7）、RowSlot 泄漏/预建（P2）、快捷键/F6/Ctrl+Tab/Esc 18 层实际绑定严重不全（P1-8）。 |
| §6.5 11 个 Stage 2 零冲突插槽 | **不通过（需补 205 父文件）** | 已建 11 个 `features/<domain>/mod.rs` 与 `contracts/{intent,ports,drag,viewport}.rs`，提供 `CardRenderPort`/`MessageExtrasPort`/`RailSlotPort`/`AuxSlotPort`/`SettingsExtraPagesPort`/`PaletteCommandRegistry`/`TableViewportHook`/`GhostPresentHook`/`DraggedThreadRef`/`thread_drag_value`，`FeatureCtx` 含 `store/emit/ports/window_scope`，父文件已调用各域 `mount/install`（`shell/layout.rs`、`shell/overlays.rs`、`shell/mod.rs:124`）。但：206/208/211/213/215 必需的多类事件载荷被 reducer 丢弃且无 `UiStore` 存储口；`RevealAnnotation` 载荷被 dispatch 丢弃；`FeatureCtx` 无 `install` 意图处理器注册口；18 层 Esc/菜单关闭意图缺失；Ctrl+Tab/Ctrl+1..9/Ctrl+Shift+T/F6/Ctrl+Shift+N/Ctrl+O 未绑定。Stage 2 11 单目前无法在不修改 `bridge/reducer.rs`、`bridge/dispatch.rs`、`contracts/intent.rs`、`shell/mod.rs` 的前提下完成，零冲突目标未达成（P1-8）。 |
| §6.6 205/217 交付门槛 | **未达可签收** | 现有单测覆盖 60 tok/s 合并与同步参考逐字节一致（`bridge/mod.rs:180-270`）、Lagged 顺序/草稿保护（`bridge/mod.rs:272-430`）、Esc 18 层/11 阻断层（`esc_stack.rs` 单测）、12 项 guard（`shortcuts.rs` 单测）、断点（`layout.rs` 单测）、行局部性（`rows.rs` 单测）。但缺少：60 tok/s×120s/7200 增量、容量 1/2 故障注入、再次 Lagged、远端流与同批 Open+Delta、双窗 50 次开关、无焦点/监控静止 30s 零 RAF/零重绘、presented 时间戳采样；且当前 P1 缺陷会导致真实场景丢 token/丢窗/丢偏好，尚不满足 §6.6 的“逐字节一致、事件完整、无残留”验收口径。 |

**最终裁决：`request_changes`**。建议至少修复 P1-1 至 P1-8 并补相应故障注入/绑定测试后，再提交 Round 2 只读复核。
