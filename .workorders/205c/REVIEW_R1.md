# 独立代码审查报告 · `R-205c`（工单 `205c` — F-Stage1 Round 2 共享层串行收口）

```
verdict: approve_with_notes
checked_commit_sha: b7908a7bbcf93de5c812aa92a418e9563a6e046e
branch: wo/205c-stage1-r2-closure
baseline: feat/nsh-migration @ 380d701e56cc284269599a8a8a1cf2755fa95322
diff: 21 files, +7178 / -861, all under crates/app-nsh/src/
```

**审查方式**　全程只读：`git log/diff/name-only`、源码逐行阅读与对抗式事件序列推演。**未运行任何 `cargo` / `rustc` / 应用 / GUI / 单测 / 格式化器**，未修改任何源码、清单、锁文件或 Git 状态，仅写入本报告。编译、测试与格式结论引用任务书给出的主监督 S 串行验证记录（80 passed / 0 failed / 0 ignored，`cargo check --bins --tests` 0 告警，`rustfmt --edition 2024 --check` 退出码 0），本人未独立复现。

---

## 一、结论摘要

| 项目 | 结论 | 残留问题 |
|---|---|---|
| `R2-01` F3 受控退出与最后一窗 | **主路径清零** | P2-11（`begin_graceful_quit_rc(false)` 只登记不关停）、P2-13（测试根为镜像而非 `render_app_root`） |
| `R2-02` F3 写 A 耗尽阻断 B/C | **主路径清零** | P2-03（Disconnected 后重试定时器不停止自旋） |
| `R2-03` F2/F4 新建身份转换 + 空串草稿键 | **主路径清零** | P2-01（远端待创建仅按 `(host, shared_workspace)` 认领）、P2-08（Error 清理 pending 过宽）、P2-09（pending 无超时） |
| `R2-04` F4 搜索/分页按消费域隔离 | **主路径清零** | P2-07（`LibraryInspector` 无关闭/切目标作废；`DispatchCore` 裸派发可绕过单飞） |
| `R2-05` F4 恢复代/归属/错误/超时 | **主路径清零** | P2-02（`finish_recovery` 不清 stale 计数）、P2-10（定时器早醒可能漏超时）、P2-12（恢复命令被非恢复项堵住时不报 Disconnected） |
| `R2-06` F6 单一权威标签等 | **主路径清零** | P2-05（`InitialStateLoaded` 非 hydrate 路径只裁内存不落偏好）、P2-06（`start_in_new_thread_mode` 生产无写入点）、P2-14（`UpdatePreferences` 整份覆盖仍可回退标签） |
| `R2-07` F8 让出/时间戳/签收 | **清零** | 仅 P2 观察项（测试以直接调用模拟泵循环） |
| `Prep-A` 逐事件转换 | **部分完成** | P2-04（远端 `RemoteThreadUpdated(ThreadStateUpdated)` 正常完成不产 `ThreadTransitionRecord`）、P2-15（队列无人排空时无界增长） |
| `Prep-B` 多槽位复查 + 重验 | **完成** | P2-16（组合器不按批注类别过滤，另一域复查器仍被调用） |
| `Prep-C` 表格上下文/Rail/右抽屉/窄屏浮层 | **完成** | 无 |
| `Prep-D` Unix `libc::localtime_r` | **完成** | 仅注释过期（`platform_open.rs:702`） |
| `Prep-E` `GhostPresentTracker` | **完成** | 无 |

- **P0：0 项。**
- **P1：0 项。** `AUDIT_REPORT_R2.md` 第三节 7 组 P1 的主失败路径均已在源码中形成闭环，并有对应反例回归测试；未再找到可从调用顺序直接推出的主line失败路径。
- **P2：16 项**（见第四节，均附文件:行号与可复现反例路径）。多数为窄条件竞态、诊断/清理不完备或交接边界遗留，不阻断 Wave 2A 从本 SHA 扇出，但建议 S 在新冻结前一并评估。

---

## 二、范围与白名单核验（只读）

`git diff --name-only 380d701..b7908a7` 共 21 个文件，全部位于 `crates/app-nsh/src/` 共享层，且全部属于 `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json` 的 38 个 `app-nsh/src` 父文件：

`bridge/{dispatch,ingress,mod,pump,recovery,reducer,stream}.rs`、`contracts/{intent,mod,ports,viewport}.rs`、`platform_open.rs`、`shell/{esc_stack,layout,mod,overlays,session_tabs}.rs`、`store/{mod,signals}.rs`、`theme/preferences.rs`、`window/mod.rs`。

- `Cargo.toml`、`Cargo.lock`、`crates/app-nsh/Cargo.toml`、`build.rs`、`third_party/**`、`features/**`、`crates/{app,core,cli,relay}/**`：**零改动**（与任务书一致）。
- 说明：`shell/esc_stack.rs`、`contracts/mod.rs`、`store/signals.rs` 三份不在 `DISPATCH.md §0` 的**枚举**清单内，但均属冻结基线内的 `crates/app-nsh/src/` 共享层父文件，与审查任务书"21 个共享层文件"表述一致；不构成越界修改，仅记录枚举口径不一致（见 P2-17）。

---

## 三、逐项对抗审查

### R2-01 F3 受控退出与最后一窗 — 主路径通过

- **启动即 Explicit**：`window/mod.rs:65-66` 的 `quit_mode_for_lifecycle` 对 `DesktopCoupled`/`BackgroundHost` 恒返回 `QuitMode::Explicit`；`shell/mod.rs:288` 在窗口挂载前调用 `sync_quit_mode_for_lifecycle(lifecycle_mode)`，根托盘 effect（`shell/mod.rs:296-318`）每次仍钉在 Explicit。对照 `C/core/windows.rs:225-283`：`quit_mode=Explicit` 时 `mode.quits(os)==false`，移除最后一窗不会再压 `DesktopCommand::Quit`；`SetQuitMode` 为 core-handled，随首帧 commit 生效。
- **三类关闭语义**：
  - `shell/mod.rs:395-412`：`DesktopCoupled` 关主窗（含 Settings 共存时同批置 `settings_open=false`）→ `begin_graceful_quit(ui, true)`；仅关 Settings（`shell/mod.rs:460-472`）不触碰 `workbench_open`、不退出。
  - `BackgroundHost` 且 `!explicit_exit_requested`：只刷脏稿、置 `workbench_open=false`/`main_window_hidden=true`/`settings_open=false`，不发 Quit，托盘与泵保留。
  - 显式退出：`on_quit_request`→`ExplicitQuit`、托盘 `QuitCompletely`→`ExplicitQuit`、`UiIntent::ExplicitQuit`（`dispatch.rs:1838-1846`）全部进入同一 `begin_graceful_quit`。
- **时序与唯一出口**：`dispatch.rs:735-871`（同步）/`919-1035`（异步）：
  - 幂等：`shutdown_closing` 置位前读旧值，重复触发直接 return；`claim_core_shutdown_once` 保证 `shutdown_core` 最多一次；`emit_single_quit`（`dispatch.rs:688-710`）用 `quit_emitted` 保证仅 1 次 `Quit`。
  - 等待期间不关窗、不拆泵、不撤托盘：`shutdown_closing` 只封禁非 `SaveDraft/Shutdown` 的业务命令（`dispatch.rs:213-217`）；`run_graceful_quit_async` 以 10ms 轮询 `flume::Receiver` 让出事件循环，`DraftSaved` 仍由泵归约并唤醒 waiter（`store/mod.rs:1129-1178`）；`tray_withdrawn_for_shutdown` 在回执/失败记录之后才置位（`dispatch.rs:968-972`）。
  - 回执核对：`record_draft_saved` 仅在 `version >= waiter.target_version` 时以 `applied` 唤醒；`applied=false`、超时（250ms）、`Disconnected`、发送被拒分别进入 `failed_drafts`/`rejected_drafts`；`diagnostic_summary` 输出 stderr 并写 `transient.startup_error`，同时落 `shutdown_report`。
  - `had_core` 区分离线（`core.is_none()` 且非测试 sink）与真实 worker；离线时 `core_shutdown_completed = stopped || !had_core`。
  - 系统强杀 `on_app_quit`→`begin_forced_app_quit_fallback`（`dispatch.rs:1040-1058`）：未 closing 则做限时同步清理；已 closing 则仅在未 claim 时补关停，不重复。
- **测试**：`bridge/mod.rs:2598`（真实 `nsh_core::Core` + `DesktopCommand` 采集，覆盖 Settings 共存、延迟 150ms 回执前 Quit=0 / 后 Quit=1、shutdown=1、重复退出、QuitRequest）、`bridge/mod.rs:2809`（超时/applied=false/拒收/离线）。
- **反例尝试**：未找到能在确认前提前产生 `Quit` 的路径；未找到 `shutdown_core` 被执行两次的路径（含异步进行中遭遇 `on_app_quit` 的情形，此时 claim 已被异步侧持有，兜底侧跳过）。残留见 P2-11、P2-13。

### R2-02 F3 写 A 耗尽阻断写 B/C — 主路径通过

- **队头阻断**：`retry_backpressured_with`（`dispatch.rs:382-534`）中 mutating 头 A 第 8 次失败后进入 `exhausted_backpressure`（`waiting_manual=true`）并置 `manual_head_blocked=true`、`blocked=true`，同轮后续 B/C 只回填 `remaining` 不再 `try_send`；下一轮起凡 `!idempotent && manual_head_blocked` 的条目直接回填，绝不发送。
- **新写 C 入口**：`dispatch_core_command_with_meta`（`dispatch.rs:228-243`）对 `has_pending_mutating = !idempotent && (exhausted 非空 || pending 含非幂等项)` 的新写只入队并返回 `Backpressure`，不触达通道。
- **停止定时自旋**：`arm_backpressure_retry_if_needed`（`pump.rs:1401-1440`）在 `exhausted` 非空且 pending 全为非幂等项时 `has_auto_retryable=false`，不再 arm 定时器；`retry_backpressured_with` 尾部同理不回调 hook。
- **人工语义**：`retry_exhausted_commands_with`（`dispatch.rs:538-567`）把 A 复位回队头后一次 FIFO 重试 → `A→B→C` 各一次；`cancel_exhausted_command_with`（`dispatch.rs:571-601`）删除 A 后仅当无 waiting-manual 时释放 `B→C`。`Queued/Coalesced` 成功即移出队列不重放。
- **草稿强刷后门**：`flush_all_dirty_drafts_with`（`dispatch.rs:622-682`）全部改走 `dispatch_core_command_with`，无裸 `core.try_send`（全仓 grep 仅 `try_send_to_transport` 一处真实发送）；被拒稿进入 `rejected`，绝不计入 `flushed`/已保存；退出封口期被拒还写 stderr 与 `transient.startup_error`。
- **同键 SaveDraft 合并**：`try_coalesce_tail_save_draft`（`dispatch.rs:177-202`）自队尾反向扫描，遇 `waiting_manual` 或非 `SaveDraft` 写即返回 false，不越过因果屏障。
- **测试**：`bridge/mod.rs:2985` 用容量 1 真实通道让 A 连续失败 8 次耗尽，断言恢复容量后 B/C 发送 0、hook 不自旋，并分别验证人工重试 `[A(true),B(false),C(true)]` 与取消 `[B(false),C(true)]`，另覆盖 Disconnected 保留、合并跨屏障、ResolveApproval 一次性不重放。
- **反例尝试**：未能构造 B/C 在 A 未处理前被发送的路径。残留见 P2-03。

### R2-03 F2/F4 新建身份转换 + 空串草稿键 — 主路径通过

- **草稿目标隔离**：`contracts/intent.rs:60-92` 新增 `DraftTarget::{Current, LocalNewThread, Thread}`；`from_target_owner(Some(""))→LocalNewThread`，`apply_draft_mutation_target`（`dispatch.rs:1079-1110`）将 `LocalNewThread` 固定解析为 `None`，不再回退 `active_thread_id`；`Current` 才取 `active_composer_draft_key()`。测试 `bridge/mod.rs:3212` 覆盖"空白新稿编辑→切同版本 B→迟到编辑"不污染 B。
- **远端新建**：`UiIntent::NewThread`/`LatestSelectionTarget::NewThread` 增加 `host_id`/`shared_workspace_id`；`handle_intent NewThread`（`dispatch.rs:1261-1317`）进入远端草稿态并 `notify_recovery_target(None,None)`。`build_submit_command`（`dispatch.rs:2384-2433`）在发送前拒绝非空 `references`（及 images）并保留草稿、返回明确原因。`handle_submit_draft`（`dispatch.rs:1951-2081`）登记 `PendingThreadCreate{origin, selection_gen, host_id, shared_workspace_id, workspace_id, draft_key, draft_version, is_queued_submit}`，并对同 host 的并发远端创建做单飞拒绝。
- **远端成功转换**：`reducer.rs:1494-1601` 仅在 `RemoteThreadOpened` 与 pending 的 `(host_id, shared_workspace_id)` 匹配时消费 pending；若 `latest_selection` 仍为该次 `NewThread{selection_gen}` 才抢占活动视图、更新 `latest_selection`→`Thread(host, tid)`、绑定远端流（泵侧改为只在 `reduce` 实际产出 `RebindRemoteStreamScope` 后 `bind_scope`，`pump.rs:671-693`）、清稿按 `clear_draft_if_version_matches(owner, draft_version)` 版本匹配；若已切走只更新 `remote_host_states` 侧栏数据，不动活动视图/不绑流。失败（`reducer.rs:2055-2085`）清 pending、保稿、报错，不自动重发。
- **本地成功转换**：`ThreadCreated`（`reducer.rs:276-359`）与 `PromptSubmitted(created_new_thread)`（`reducer.rs:720-804`）在未切走时把 `latest_selection` 从 `NewThread` 转为真实本地 `Thread(tid)` 并同步恢复目标与权威标签入口；切走分支（含 queued submit 迟到建线程）保留原活动视图不抢焦。
- **测试**：`bridge/mod.rs:3202` 覆盖四类场景（空串隔离、本地首发后同 ID 尾页被接受、远端新建→Opened→首增量→版本匹配清稿、切走不抢焦、期间新编辑保稿、失败保稿不重发、非空 references 发送前阻断）。
- **反例尝试**：见 P2-01（同 `(host, shared_workspace)` 的另一 `RemoteThreadOpened` 仍可被认领）、P2-08、P2-09。

### R2-04 F4 搜索与分页按消费域隔离 — 主路径通过

- **搜索**：`store/mod.rs:139-190` `SearchCoordinatorState` 为 `Sidebar`/`Palette` 各持独立 generation、待发槽与取消态，单 `in_flight` 同型单飞；`enqueue_or_dispatch_search`（`dispatch.rs:2083-2126`）每次请求 bump 本域 generation，已有在途则存本域待发槽；`reducer.rs:460-530` 先核对 `(query, inbox_only, page, page_size)` 与消费域，再核对有效代，`Palette` 只写 `palette_search_results` 且需 `palette_open`，绝不调用 `apply_search_page`；随后提升下一待发并派发。`ClosePalette`/`DismissOverlay(CommandPalette)` 递增 Palette generation 并清结果；`Error("SearchThreads")` 释放槽并泵下一项。
- **分页**：`store/mod.rs:205-300` `PageCoordinatorState` 按 `(consumer, direction)` 四路独立 generation 与待发槽，`Older`/`Newer` 各一在途槽；`enqueue_or_dispatch_page`（`dispatch.rs:2128-2183`）含 `host_id/thread_id/direction/cursor_seq/limit/until_seq/generation`；`DispatchCore(LoadTranscriptUntilSeq)` 归入 Transcript/Older；`reducer.rs:531-680` 按回包类型匹配在途槽，按 `consumer` 写各自缓冲（Inspector→`library_inspector_page`，Transcript→模型），无效代丢弃并提升下一项；`SelectThread`/`NewThread` 仅 `invalidate_consumer(Transcript)`；`Error` 按操作名释放对应方向并泵下一项。
- **测试**：`bridge/mod.rs:3661` 覆盖同词异页长（Palette 20 / Sidebar 50）、关闭重开后旧回包、Inspector 与 Transcript 同线程异游标、双方向、`LoadTranscriptUntilSeq` 与错误后泵下一项，断言互不串写。
- **反例尝试**：见 P2-07。

### R2-05 F4 恢复代过背压、先判归属、真实远端错误、运行期超时 — 主路径通过

- **恢复元数据贯通背压**：`BackpressuredCommand.recovery: Option<RecoveryCommandMeta>`（`store/mod.rs:495-514`）；`dispatch_recovery_command_with` 在发送前核验 `is_recovery_meta_valid`（`dispatch.rs:213-221`），`retry_backpressured_with` 每次重试前核验，过期直接丢弃（`sent` 不递增，发送数 0）；成功受理调 `recovery_accepted_hook`；幂等耗尽/断连调 `recovery_failure_hook("RecoveryRetryExhausted"/"CoreDisconnected")`（`dispatch.rs:514-522`）。
- **最新意图优先 + 先判归属**：`active_reload_targets`（`pump.rs:948-976`）优先 `latest_selection`（含 `NewThread` 空态与远端目标），否则退回模型；`notify_recovery_target` 在借用冲突时缓存 `pending_recovery_target`，泵每批起始 `flush_pending_recovery_target` 同步（`pump.rs:86-91`）；切到 `(None,None)` 立即 `finish_recovery`。`pump.rs:631-645` 在 `reduce()` 与流绑定之前调用 `classify_incoming_event`，`DropStale` 时仅推进 applied 水位直接返回，不归约、不推进代、不绑流。`RemoteThreadOpened` 的流绑定改为依据 `reduce` 实际产出的 `RebindRemoteStreamScope`。
- **真实远端错误**：`recovery.rs:766-823` 用 `parse_operation_and_target` 解析 `OpenRemoteThread(host/tid)`/`RemoteThreadStream(host/tid)`（已核对 `crates/core/src/command/remote_views.rs:889-896,1039-1051` 实际格式），并按当前恢复目标 `(host, tid)` 比对；无关 host/thread 不解除隔离；`RecoveryTimeout/CoreDisconnected/RecoveryRetryExhausted` 恒匹配当前恢复；`SelectThread/SelectThreadAtSeq` 仅在本地目标阶段匹配。
- **运行期超时**：`RecoveryCoordinator` 新增 `stage_deadline/stage_timeout`，`begin_resync_at`、`on_initial_state_loaded`（转 hydrate）、`advance_to_active_thread_reload`、`update_user_target` 均设置/重置 deadline；`check_stage_timeout` 到期产出 `RecoveryTimeout` 并走 `on_recovery_failure`；泵侧 `sync_recovery_timeout_timer`（`pump.rs:1368-1398`）按 deadline 生成/取消定时任务，`check_recovery_timeout` 解除隔离、标记 `NeedsPageReload`、写 `recovery_error` 并弹 Toast。启动重取阶段 `evaluate_initial_snapshot_watchdog` 改为 6s 重试一次、12s 报错。
- **测试**：`bridge/mod.rs:3901` 覆盖跨批背压旧 `SelectThread(A)` 在切 `NewThread` 后发送数 0、两代同型 `InitialStateLoaded` 旧包在 `reduce` 前丢弃且不改模型、同 `thread_id` 异 host 不完成恢复、真实格式远端错误解除隔离、无关 host 错误不解除、运行期 `RecoveryTimeout`、两段启动看门狗。
- **反例尝试**：见 P2-02、P2-10、P2-12。

### R2-06 F6 单一权威标签 + 二次恢复保护 + 归档清理 + 启动正文 — 主路径通过

- **单一权威**：`UiPreferences::open_session_tab`（尾插、满 64 拒绝）与 `SessionTabsState::open_tab`（`session_tabs.rs:91-115` 改为尾插、满 64 拒绝、不改 active）同构；生产路径统一走 `UiStore::open_and_activate_session_tab` / `close_session_tab_authoritative` / `reopen_closed_session_tab_authoritative` / `remove_session_tabs_authoritative`（`store/mod.rs:972-1100`），每次由同一次 `update_ui_preferences_if_changed` 的权威结果派生 `session_tabs` 与 `model` retention（`sync_preferences_from_authoritative`）。`reducer.rs` 中原先分别改偏好与内存的调用已全部替换；`grep` 确认无其它生产代码直接改 `session_tabs` 或偏好标签。
- **二次恢复保护**：`arm_hydration_guard`（`store/mod.rs:955-963`）按当前偏好 hydration 需求重设 `pending_initial_hydration` 并递增 `hydration_guard_gen`；泵在 `Lagged` 与 `AcceptedWithGap` 开启恢复时、以及 `InitialStateLoaded→HydratePinnedThreads` 时调用；`InitialStateLoaded` 归约在 `awaiting_hydration` 时跳过裁剪，`PinnedThreadsHydrated` 完成后再校准并仅在模型有权威数据时持久化。
- **归档/撤权清理**：`ThreadArchived`→`remove_session_tabs_authoritative`（`reducer.rs:1910-1930`）；`PairedPeerRevocationUpdated`/`PairedPeerRemoved` 同步删对应 host 标签并清 unread 前缀。
- **启动正文**：`maybe_schedule_startup_active_tab_load`（`reducer.rs:2170-2240`）在 `InitialStateLoaded`/`PinnedThreadsHydrated` 后对有效活动标签（本地已驻留且未归档 / 远端 peer 未撤销）置 `latest_selection` 并派发 `SelectThread`/`OpenRemoteThread`；`start_in_new_thread_mode` 为真时保持空白；启动命令补齐 `SyncAllHarnessDefaults`/`ListArchivedThreads`/`SampleMemoryTelemetry`（`ingress.rs:81-101`，对照 `crates/app/src/layout/mod.rs:1561-1594`）。
- **测试**：`bridge/mod.rs:4182` 覆盖 `A→B→close→undo→restart` 三处一致、64→65、二次恢复缺页标签补回、归档活动项 + 远端撤权 + 设置补丁交错、启动活动标签拉正文与空白新稿不覆盖。
- **反例尝试**：见 P2-05、P2-06、P2-14。

### R2-07 F8 满 128 让出、切段时间戳、内容绑定签收 — 通过

- **预算让出**：`PumpStepOutcome.hit_budget` 在 `processed >= max_frames || elapsed >= budget` 任一命中时置 true（`pump.rs:245-330`），`should_yield_after_pump_step(overflow_len, outcome)` 在 `overflow>0 || hit_budget` 时让出；泵循环改为 `if need_yield { timer(PUMP_YIELD_DELAY).await }`（`pump.rs:1332-1339`），隐藏窗可运行、空闲仍纯阻塞。
- **入队打点与切段**：泵在 `recv_async().await` / `try_recv()` 出队即打 `Instant::now()` 并随 `(frame, Instant)` 在 `overflow` FIFO 与 `unprocessed_stamped_frames` 间保真传递；`stream.rs` 的 `LocalStreamCoalescer`/`RemoteStreamBatchState` 新增 `pending_first_received_at`，切段时用新段自己的 `received_at` 替换，flush 携带 `first_received_at`；泵内旧的全局 `local/remote_first_received_at` 水位已删除。
- **enqueued_at 不伪造**：`RenderLatencySample.enqueued_at: Option<Instant>`；泵归约处取 `lookup_replay_enqueued_at(flush.min_seq)`，默认 `None`，仅回放生产者通过 `set_replay_enqueue_time_lookup` 提供真实值时 `Some`。
- **内容绑定签收**：`RenderLatencySample` 冻结 `content: LatencyContentKey{host_id, thread_id, item_id}` 与 `present_state: {Unshown,Skipped,Failed,Presented}`；新增 `VisibleContentScope` 与 `mark_render_latency_presented_for_scope` / `mark_render_latency_frame_outcome_for_scope`，按 `(host_id, thread_id, visible_item_ids)` 匹配并只签收 `Unshown` 且 `seq <= through_seq` 的样本；旧 `mark_render_latency_presented_for_window` 仅对 `content.thread_id` 为空的无归属样本生效，不再替隐藏会话背书。
- **测试**：`bridge/mod.rs:4569` 覆盖 128×3 每批 `hit_budget=true` 且 `should_yield` 为真、零丢帧零乱序、2ms 预算保留 3 帧带原时间戳、A/B 交替 `B.received_at==t_b`、默认 `enqueued_at=None` 与回放 `Some`、同窗可见 A 签收后隐藏 B 仍 `Unshown`、`Skipped` 计数。
- **说明**：128×3 用例直接调用 `process_stamped_frames_with_budget` + `should_yield_after_pump_step` 验证，未在真实 `spawn_event_pump` 循环里注入（属测试强度观察项，不计问题）。

### Prep-A 逐事件 `ThreadTransitionRecord` — 部分完成（P2-04）

- `ThreadTransitionRecord` 增加 `host_id`、`prev_state`；`store/mod.rs:1096-1105` 同时写 `last_thread_transition` 并入队 `thread_transitions`，`drain_thread_transitions` 按序排空；`EffectRequest::NotifyObservers{event, transition}` 在通知前把当条转换写入 `last_thread_transition`，使逐事件观察者拿到精确前态。
- 已接的三处：`TurnStopped`（`reducer.rs:815-832`）、`ThreadStateUpdated`（`reducer.rs:1213-1227`）、`RemoteThreadStopped`（`reducer.rs:1725-1744`）。同批 A 正常结束、B 运行、C 用户停止三条转换完整可区分（测试 `bridge/mod.rs:4815`）。
- **缺口**：远端线程经 `CoreEvent::RemoteThreadUpdated{update: RemoteThreadViewUpdate::ThreadStateUpdated{..}}` 的正常 running→completed 迁移（`reducer.rs:1603-1661`）未生成 `ThreadTransitionRecord`；见 P2-04。

### Prep-B 多槽位 `CompositePreflightReviewPort` + `PreflightRevalidateRegistry` — 完成

- `contracts/ports.rs:184-360`：具名 `register/unregister/has_slot`；空批注 `Ready`；无任何槽位时回落 `DefaultPreflightReviewPort`（非空批注 `Blocked`）；非空批注缺所需类别槽位 fail-closed `Blocked`；`merge_preflight_outcomes` 严格按 `Blocked > StaleLocked > NeedPage > Loading > Ready`，双 `StaleLocked` 合并去重 stale IDs 并保留双原因。`set_preflight_reviewer` 兼容转发到 `default` 槽。
- `PreflightRevalidateRegistry`（`ports.rs:363-420`）快照后回调，不持 `RefCell` 借用；`FeatureCtx::register_preflight_reviewer/unregister_preflight_reviewer/register_preflight_revalidate_listener/notify_preflight_revalidate` 齐备；`UiStore` 构造即安装 composite 为默认复查器，`ports.preflight_review` 与 `store.preflight_review` 指向同一 `Rc`。
- 测试 `bridge/mod.rs:4890` 用两个独立替身验证互不覆盖、缺失类别 fail-closed、双 `StaleLocked` 合并、通知回调。观察项见 P2-16。

### Prep-C 表格上下文 / Rail 目标 / 右抽屉缩放同步 / 窄屏浮层 — 完成

- `wrap_table_scroll_with_viewport_hook` 透传 `TableScrollContext` 到 `apply_table_viewport_hook_with_context`（新增 `TableViewportContextHook` + `set_table_viewport_context_hook`，无 context hook 时回落旧 hook）；测试用真实 Core 挂载断言 `block_key=="tbl-42"` 保留。
- `PromptRailHostContext::scroll_to_anchor` 改为 `Rc<dyn Fn(CardTargetContext, Option<i64>)>`，`shell/layout.rs:315-321` 用 `target.host_id/shared_workspace_id/thread_id` 组装 `SelectThread`，消除 `host_id: None` 硬编码。
- 右抽屉：`compute_shell_metrics` 在 drawer 模式按 `right_panel_user_open` 显式意图计算可见性；新增 `open_right_panel_with_intent`/`close_right_panel_with_intent`/`sync_viewport_resize`；`shell/mod.rs:421-427` 窗口 bounds 变化改为 `sync_viewport_resize` 同步 `right_panel_open` 与 `viewport_width/height`，`OpenRightRoute`/`CloseRightPanel`/`DismissOverlay(ResponsiveDrawer)` 改走意图函数；单测覆盖 `680↔760↔1280` 与反向及关闭保持。
- 窄屏浮层：`NarrowSidebarOverlayPort` + `set_narrow_sidebar_overlay` + `signals.narrow_sidebar_drawer_open`；`overlays.rs:37-104` 全窗不裁剪宿主（`top: TOPBAR_HEIGHT` 起、全宽、`pointer_events` 自动/背景点击关闭）；`ToggleSidebar` 在 `<760` 切换该信号并关闭右抽屉；`Esc` 栈新增 `NarrowSidebarDrawer` 层（在 toast/清选区之后、其余之上取关闭）；`sync_viewport_resize` 在拉宽到 `>=760` 时自动收起。测试用替身验证接入与 Esc 关闭。

### Prep-D Unix `libc::localtime_r` — 完成

- `platform_open.rs:836-857` 改用 `libc::time_t::try_from(secs).ok()?`、`libc::tm`、`libc::localtime_r`，`tm_year/tm_mon` 用 `checked_add` 防溢出；`crates/app-nsh/Cargo.toml` 的 `[target.'cfg(unix)'.dependencies] libc = "0.2"` 为 205a 既有声明（本增量未改清单）。仅 `platform_open.rs:702` 文档注释"zero extra crate dependencies"已过期（P2-18 琐记）。

### Prep-E `GhostPresentTracker` 窗口/帧/失焦校验 — 完成

- `contracts/viewport.rs:96-230`：记录 `expected_window_id`、`window_active`、`window_occluded`、`last_confirmed_frame_id`；`confirm_presented` 要求活动未遮挡、`window_id==expected`、`frame_id>0 && > last_confirmed`、`key` 匹配当前 pending；`is_presented`/`is_presented_for` 同步校验窗口与帧；`invalidate_on_window_blur`/`set_window_active`/`set_window_occluded`/`record_frame_skipped_or_failed` 清空已签收；注释明确真实 compositor Present 生产者仍留 208/202/216 验证。单测覆盖错窗、旧帧、失焦、遮挡、跳帧。

---

## 四、问题清单（P0 / P1 / P2）

### P0（阻断）：无

### P1（阻断 Wave 2A）：无

### P2（不阻断，建议随新冻结评估）

**P2-01　远端待创建仅凭 `(host_id, shared_workspace_id)` 认领任意 `RemoteThreadOpened`，同共享工作区的另一在途远端打开可被误认领**
- 位置：`crates/app-nsh/src/bridge/reducer.rs:1501-1510`（匹配条件）、`:1566-1584`（转换 `latest_selection` 并按版本清稿）；`bridge/dispatch.rs:1914-1943`（`OpenRemoteThread` 为幂等命令，不检查 `pending_thread_create` 直接发送）。
- 反例：用户先在慢速 peer `peer-r/sw-r` 上点开线程 `X`（`OpenRemoteThread` 已受理，`crates/core/src/command/remote_views.rs` 中该命令是异步连接，`RemoteThreadOpened` 在连接完成时发回，不保证与后续命令的 FIFO 顺序）；随后在 `peer-r/sw-r` 发起远端新建（`CreateRemoteThread` 登记 pending）。若 `RemoteThreadOpened(X)` 先到，其 `(host, shared_workspace_id)` 与 pending 完全一致 → `matched_pending_create` 取走 pending，`latest_selection` 被改为 `Thread(peer-r, X)`，原新建草稿若版本未变被 `clear_draft_if_version_matches` 清空；真正的 `RemoteThreadOpened(T)` 到达时 pending 已空且 `matches_remote(peer-r, T)` 为假 → 只更新侧栏，用户看不到新建线程。
- 建议最小修复：远端创建 pending 期间，对同 `(host, shared_workspace)` 的 `OpenRemoteThread` 也纳入串行（或对 pending 期间的 `RemoteThreadOpened` 仅当 `tid` 不在已有 `remote_host_states` 且 `latest_selection` 仍为本次 `NewThread{selection_gen}` 时认领；否则只更新侧栏不消耗 pending）。

**P2-02　`finish_recovery()` 不清空 `stale_*_to_drain`，迟到/永不返回的旧回包计数会吞掉下一次合法响应**
- 位置：`crates/app-nsh/src/bridge/recovery.rs:810-820`（`finish_recovery` 只清 stage/pending/isolated，不动 `stale_initial_to_drain`/`stale_hydrate_to_drain`/`stale_local_to_drain`/`stale_remote_to_drain`）；`classify_incoming_event` 在 `:419-470` 无条件优先消费这些计数。
- 反例 A：代 1 `LoadInitialState` 已受理，新 `Lagged` 开启代 2（`stale_initial_to_drain=1`）；代 2 命令因通道背压未及时送达/或超时触发 `RecoveryTimeout` 结束恢复；此后代 3 的**唯一** `InitialStateLoaded` 到达时被当作 stale 丢弃，代 3 卡到超时。反例 B：恢复重载目标 A 已受理后用户切 B（`stale_local_to_drain=[A]`），旧 `SelectThread(A)` 实际返回 `CoreEvent::Error("SelectThread")` 而非 `ThreadSelected(A)`（`crates/core/src/command/dispatch.rs:1700-1780` 的 `map_err` 路径），计数永不清零；之后用户再点 A，合法的 `ThreadSelected(A)` 被当作 stale 丢弃一次。
- 建议：`finish_recovery()`（以及 `begin_resync_at` 开启新代时）对无法再确认归属的 stale 计数做保守清理或加代际标记，只在仍处于同一恢复代时消费。

**P2-03　`Disconnected` 后自动重试定时器不停止，仍按 `BACKPRESSURE_RETRY_DELAY` 持续尝试**
- 位置：`crates/app-nsh/src/bridge/pump.rs:1401-1440`（`arm_backpressure_retry_if_needed` 的循环只在 `!still_auto_retryable` 或 `shutdown_closing` 时退出）；`bridge/dispatch.rs:455-465`（`Disconnected` 把条目放回 `remaining` 并返回，不置任何"断连停止自动投递"标记）。
- 反例：待发队列有 1 条 mutating 写，通道断开。`retry_backpressured_commands` 返回后条目仍在 `pending_backpressure`；定时任务每 40ms 再调一次，永久循环（仅 `show_deduped` 抑制重复 Toast）。与 `DISPATCH.md §1.2`"`Disconnected` 停止自动投递并保留未决状态"的字面要求不符。
- 建议：在 `UiStore` 记录 `transport_disconnected`（成功发送时清除），`retry_backpressured_with` 遇到 Disconnected 置位，`arm_backpressure_retry_if_needed` 与定时循环遇该标志立即停止。

**P2-04　`Prep-A`：远端线程经 `RemoteThreadUpdated(ThreadStateUpdated)` 的正常完成不产出 `ThreadTransitionRecord`**
- 位置：`crates/app-nsh/src/bridge/reducer.rs:1603-1661`（非 delta 分支只更新模型与 dirty，不构造/记录转换）；对比本地 `ThreadStateUpdated`（`:1190-1227`）与 `RemoteThreadStopped`（`:1725-1744`）均记录。
- 反例：远端线程 running → completed（`RemoteThreadViewUpdate::ThreadStateUpdated`，`crates/core/src/peer/rpc.rs:272-275`）到达；`last_thread_transition`/`thread_transitions` 无记录，观察者与 `208` 队列自动出队拿不到这次转换。
- 建议：在 `RemoteThreadUpdated` 的非 delta 分支按 `ThreadStateUpdated` 前后态补记 `ThreadTransitionRecord{host_id: Some(host_id), ..}`。

**P2-05　`InitialStateLoaded` 在无需 hydration 时只裁内存 `SessionTabs`，不更新持久化偏好**
- 位置：`crates/app-nsh/src/bridge/reducer.rs:201-208`（`if !awaiting_hydration { tabs.reconcile_with_store(&model); }` 之后没有 `retain_session_tabs_preference` / `sync_preferences_from_authoritative`）；对照 `PinnedThreadsHydrated` 分支 `:237-246` 有持久化校准。
- 反例：启动偏好中只有远端标签（无 local 标签/置顶 → `pending_initial_hydration=false`），其中 `remote:peer-rev:r-1` 的 peer 已撤销。`InitialStateLoaded` 后内存 tabs 被裁掉，但 `UiPreferences.session_tabs` 仍保留；之后任意一次 `open_and_activate_session_tab`/`close_session_tab_authoritative` 会 `sync_from_preferences` 把已裁标签重新灌回内存，内存/偏好/retention 再次分叉。
- 建议：该分支把 `reconcile_with_store` 的差异也落回权威偏好（复用 `remove_session_tabs_authoritative` 或 `retain_session_tabs_preference` + 重新同步）。

**P2-06　`start_in_new_thread_mode` 在生产路径没有任何写入点，"启动新稿模式"保护仅测试可触发**
- 位置：`crates/app-nsh/src/store/mod.rs:667`（字段）、`:892`（恒 `false`）；`bridge/reducer.rs:2171`（唯一读取）；`bridge/mod.rs:4546`（唯一写入，测试直接赋值）。
- 说明：当前 `LaunchConfig`（`crates/app-nsh/src/runtime.rs:20-70`）没有"新建启动"参数，故暂无主line触发；若后续以 CLI 参数引入新稿启动，需要在此处接线，否则首快照仍会按持久化活动标签自动 `SelectThread` 覆盖空白新稿。
- 建议：在 `UiStore::new_with_options`/`BootstrapSnapshot` 增加显式标志并由此字段承载，或至少在注释中标注为待接线入口。

**P2-07　`R2-04` 两处交接边界：`LibraryInspector` 关闭/切目标不作废在途页；`DispatchCore` 裸派发可绕过单飞**
- 位置：`crates/app-nsh/src/bridge/dispatch.rs:1925-1943`（仅拦截 `LoadTranscriptUntilSeq`，`LoadOlderTranscriptPage`/`LoadNewerTranscriptPage` 落到 `dispatch_core_command` 裸发）；`bridge/reducer.rs:531-570`（`OlderTranscriptPageLoaded` 只按 `req.thread_id == tid` 匹配，不核对 `cursor_seq/limit/until_seq`）；`CloseRightPanel`/`DismissOverlay(ResponsiveDrawer)` 未 `invalidate_consumer(LibraryInspector)`。
- 反例：Inspector 在途请求（thread X，before_seq=50）期间，某功能通过 `UiIntent::DispatchCore(LoadOlderTranscriptPage{thread_id:X, before_seq:80})` 裸发；其回包先到，因 `thread_id` 相同被匹配为 Inspector 在途请求并写入 `library_inspector_page`（游标 80 的正文页冒充检查器页）。或：关闭右抽屉后 Inspector 回包仍写入 `library_inspector_page`。
- 建议：`DispatchCore` 对 `LoadOlderTranscriptPage`/`LoadNewerTranscriptPage` 也走协调器（或拒绝并提示用类型化 intent）；关闭右抽屉时 `invalidate_consumer(LibraryInspector)`。

**P2-08　`CoreEvent::Error` 清理 `pending_thread_create` 的条件过宽**
- 位置：`crates/app-nsh/src/bridge/reducer.rs:2058-2085`：`base_op` 为 `CreateRemoteThread | SubmitPrompt | SubmitAnnotatedPrompt | SubmitMediaPrompt | CreateThread` 任一即清空 `pending_thread_create`（不校验是否属于该次创建）。
- 反例：远端创建 pending 期间，另一个会话发送普通 prompt 失败（`Error{operation:"SubmitPrompt"}`）→ 新建 pending 被清空；随后真正的 `RemoteThreadOpened` 到达时不再按 pending 转换 `latest_selection`/清稿（按普通 open 走 `matches_remote`，若用户仍在 `NewThread` 则被判 stale，新建线程只进侧栏）。
- 建议：仅当 `base_op == "CreateRemoteThread"` 且错误 operation 的目标 `(host/sw)` 与 pending 匹配，或 `CreateThread`/本地创建且 `latest_selection` 仍为该次创建时清理；或为本地/远端 pending 记录可核对的目标串再比对。

**P2-09　`pending_thread_create` 无超时/结果不明确清理路径**
- 位置：`crates/app-nsh/src/store/mod.rs:330-342`（结构体无 deadline）；`bridge/dispatch.rs:2028-2042`（同 host 远端创建单飞拒绝依赖该 pending 被清空）。
- 反例：`CreateRemoteThread` 已受理但 Core 既不发 `RemoteThreadOpened` 也不发 `Error`（例如事件被 `Lagged` 吞掉后恢复只取快照）。pending 永驻，之后对同一 host 的远端新建一直被"已有创建中的新会话"拒绝，直到某次 `Error("SubmitPrompt")` 误清（见 P2-08）。
- 建议：为 pending 记录时间戳，在泵/恢复完成或超时后标记"结果不明确"并允许用户重试（保留草稿、不自动重发）。

**P2-10　恢复超时定时器若略早唤醒则不再重排，可能漏一次 `RecoveryTimeout`**
- 位置：`crates/app-nsh/src/bridge/pump.rs:1368-1398`：任务在 `timer(wait).await` 后调用 `check_recovery_timeout(now)`，若 `now < deadline` 返回 `None`，随后清空 `timeout_task` 槽；只有下一次泵循环（新事件）才会重新 arm。
- 反例：定时器精度导致提前数微秒唤醒且此后通道静默（无新事件）→ 该阶段永远等不到 `RecoveryTimeout`，直到用户操作触发下一批处理。概率低但存在。
- 建议：`check_recovery_timeout` 返回 `None` 且仍 recovering 时，按剩余 deadline 重新 arm 一次（或在 `sync_recovery_timeout_timer` 用 `wait.max(1ms)` 后再校验并重排）。

**P2-11　`begin_graceful_quit_rc(ui, false)` 只 claim 关停标记却不执行 `shutdown_core`**
- 位置：`crates/app-nsh/src/bridge/dispatch.rs:873-918`，末尾 `if call_nsh_quit { run_graceful_quit_async(...) } else { let _ = claim_core_shutdown_once(ui); }`。
- 说明：该函数已由 `bridge/mod.rs:22` 对外导出；以 `false` 调用时 `shutdown_core_executed` 被置真但既未关停也未发 Quit，后续任何 `begin_forced_app_quit_fallback` 都会因 claim 失败而跳过关停，形成"看似已关停实际未关停"。当前生产无调用点。
- 建议：`call_nsh_quit=false` 时复用同步收尾路径或直接移除该分支，避免公开 API 留陷阱。

**P2-12　恢复命令排在非恢复幂等项之后时，通道断开不会通知恢复协调器**
- 位置：`crates/app-nsh/src/bridge/dispatch.rs:382-534`：`blocked=true` 使后续条目本轮不再尝试；`recovery_disconnected` 只在本轮实际尝试到的恢复条目遇 `Disconnected` 时置位。
- 反例：`pending=[SearchThreads(幂等非恢复), SelectThread(恢复)]`，通道已断。每轮 `SearchThreads` 失败后 `blocked` 短路，恢复条目从未被尝试 → `recovery_failure_hook("CoreDisconnected")` 不触发；恢复只能等 6s 阶段超时产出 `RecoveryTimeout`。有界但仍偏离"断连立即通知"。
- 建议：`disconnected` 置位时扫描剩余条目中是否存在 `recovery.is_some()`，若有则统一上报 `CoreDisconnected`。

**P2-13　`R2-01` 真实根测试镜像了 `shell/mod.rs` 的窗口关闭/退出接线，未直接覆盖生产壳接线**
- 位置：`crates/app-nsh/src/bridge/mod.rs:2513-2595`（`R201RealQuitRoot` 自行重建 `.open()/.on_open_change/on_quit_request` 与 `begin_graceful_quit` 调用）。
- 说明：测试确为真实 `nsh_core::Core` + `DesktopCommand` 记录，断言也到位；但若 `shell/mod.rs:395-412` 的生产关闭回调回归（例如忘记调用 `begin_graceful_quit`），该测试不会失败。
- 建议：至少补一条直接调用 `shell::render_app_root`（或以测试探针替换 `features` 占位）的关闭序列断言，或把窗口关闭接线抽成可测函数共享。

**P2-14　`UiIntent::UpdatePreferences` 仍是整份 `UiPreferences` 覆盖，可回退并发打开/关闭的标签**
- 位置：`crates/app-nsh/src/bridge/dispatch.rs:1785-1806`（`update_ui_preferences(|slot| *slot = next_prefs.clone())` 后 `sync_preferences_from_authoritative` + `session_tabs.sync_from_preferences`）。
- 反例：Settings 侧持有旧 `UiPreferences` 快照发出 `UpdatePreferences`，其间主窗打开了新标签；整份覆盖把 `session_tabs/session_tab_active` 回退到旧值，随后内存 tabs 也被同步回旧值。`R2-06` 要求的"设置偏好编辑与主窗开标签交错互不覆盖"仅对 `UpdatePreferencePatch`（字段级）成立，测试 `bridge/mod.rs:4400-4410` 也只走了字段补丁。
- 建议：让 `UpdatePreferences` 仅合并非标签字段（保留权威 `session_tabs/session_tab_active`），或在文档/任务书中明确禁止 214 使用该入口（`AUDIT_REPORT_R2.md` 已提示禁用旧整份覆盖入口，但共享层仍保留无保护实现）。

**P2-15　`transient.thread_transitions` 在无人 `drain_thread_transitions()` 时无界增长**
- 位置：`crates/app-nsh/src/store/mod.rs:1096-1105`（每次转换 push，从不裁剪）。
- 说明：`208` 接入后会按批排空；在 `208` 尚未实现或异常时，长时间运行会持续累积（每条含 `String` 的线程 ID）。建议加一个小上限（如保留最近 256 条）或仅在存在观察者/排空方时入队。

**P2-16　`CompositePreflightReviewPort` 不按批注类别筛选复查器，另一域复查器会被无关批注调用**
- 位置：`crates/app-nsh/src/contracts/ports.rs:346-349`（`for (_, reviewer) in snapshot` 无条件调用全部已注册槽位）。
- 反例：`210`（消息）与 `211`（Diff）都注册后，草稿只含消息批注；`211` 的 Diff 复查器仍收到该请求。若 `211` 实现按"无 diff root/无磁盘核验结果"返回 `NeedPage`/`StaleLocked`，会错误阻断纯消息批注发送，与"多槽位确定性合并"的意图（各管各类别）不符。
- 建议：按 `is_diff_annotation` 分流调用对应槽位（`legacy default` 保持全量调用），或至少在 `PreflightReviewRequest` 中标注所需类别并在接口注释中约束复查器忽略非本类批注。

**P2-17　白名单枚举口径不一致（记录项，非越界）**
- `DISPATCH.md §0` 枚举 20 个文件，实际改动 21 个，额外包含冻结基线内的 `crates/app-nsh/src/shell/esc_stack.rs`、`contracts/mod.rs`、`store/signals.rs`（均为 `crates/app-nsh/src/` 共享层父文件，未触碰任何禁改路径）。建议新冻结时把共享层白名单改为"`crates/app-nsh/src/**` 共享父文件（42 份基线内）"或补齐枚举，避免后续工单口径歧义。

**P2-18　琐记：`platform_open.rs:702` 文档注释仍称"zero extra crate dependencies"**
- `Prep-D` 已改用 `libc`，注释过期，仅文档一致性问题。

---

## 五、验证证据与测试映射（只读核对）

| 任务项 | 关键实现位置 | 回归测试（`bridge/mod.rs`） |
|---|---|---|
| R2-01 | `window/mod.rs:60-73`、`shell/mod.rs:286-318,345-362,395-412`、`dispatch.rs:688-1058` | `2598`（真实 Core 根/DesktopCommand）、`2809`（超时/applied=false/拒收/离线） |
| R2-02 | `dispatch.rs:177-202,204-335,356-601,622-682`、`pump.rs:1401-1440` | `2985`（8 次耗尽、B/C 0 发送、A→B→C / B→C、断连、合并、一次性审批） |
| R2-03 | `contracts/intent.rs:57-92`、`dispatch.rs:1079-1110,1261-1317,1951-2081,2384-2433`、`reducer.rs:276-359,720-804,1494-1601,2055-2085` | `3202` |
| R2-04 | `store/mod.rs:139-300`、`dispatch.rs:2083-2183`、`reducer.rs:460-680,2090-2155` | `3661` |
| R2-05 | `recovery.rs:118-832`、`dispatch.rs:132-165,213-221,382-534`、`pump.rs:86-91,631-745,948-976,1368-1398` | `3901` |
| R2-06 | `store/mod.rs:955-1100`、`shell/session_tabs.rs:50-170`、`reducer.rs:190-250,360-420,1374-1430,1910-1930,2170-2240`、`ingress.rs:81-101` | `4182` |
| R2-07 | `pump.rs:165-330,730-830,985-1000,1226-1340`、`stream.rs:40-560`、`contracts/viewport.rs:305-630` | `4569` |
| Prep-A/B/C/E | `store/mod.rs:118-135,1096-1105`、`contracts/ports.rs:184-420,736-800`、`shell/layout.rs:58-175,315-325`、`shell/overlays.rs:37-104`、`shell/esc_stack.rs:23-102`、`contracts/viewport.rs:96-230` | `4815` |
| Prep-D | `platform_open.rs:836-857` | （Unix 分支无本机单测，静态核对 ABI/溢出检查） |

**未独立验证项**：编译、测试、格式、clippy 告警、真实 GUI/Explorer/IME/DPI、真实 compositor Present 生产者（按任务书归属 208/216/217）。

---

## 六、裁决说明

`verdict = approve_with_notes`，`checked_commit_sha = b7908a7bbcf93de5c812aa92a418e9563a6e046e`。

- `AUDIT_REPORT_R2.md` 第三节 7 组 P1 的**主失败路径**（最后一窗自动 Quit、写 A 耗尽后 B 越过 A、新建身份转换与空串草稿键、搜索/分页跨域串包、恢复代过背压/先归约/错误格式/无超时、标签双轨与二次恢复/归档/启动正文、满批不让出/切段旧时刻/伪造入队时间/窗口级盲目签收）在源码中均已形成可核对闭环，并有对应反例测试；5 项 Prep 中 Prep-B/C/D/E 完成，Prep-A 完成本地三态但缺远端 `ThreadStateUpdated` 一条（P2-04）。
- 未发现 P0 或新的 P1 级主line失败路径；遗留 16 项 P2 均为窄条件竞态、诊断/清理不完备、交接边界或测试强度问题，不构成从本 SHA 向 206/207/208/209 扇出的阻断条件。
- 建议 S 在重新冻结前顺手处理成本最低的 P2-03（Disconnected 停表）、P2-04（远端转换补记）、P2-05（非 hydrate 路径持久化校准）、P2-02（`finish_recovery` 清 stale 计数）与 P2-08/P2-09（pending create 清理条件与超时）；其余可带入 Wave 2A 交接说明。

**本报告仅针对 `b7908a7bbcf93de5c812aa92a418e9563a6e046e`；未运行 Cargo/rustc，未修改任何源码与 Git 状态。**
