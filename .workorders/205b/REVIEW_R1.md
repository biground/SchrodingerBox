# 独立代码审查报告：`R-205b`（Round 1）

## 1. Conclusion

**`request_changes`**

发现 **1 项 P1**：F7 冷启动右栏自动展开（`vw >= 1560 && has_pending`）在生产路径上是**死代码**，并且相对基线属于行为回归，而该文件属于冻结的共享文件（`store/mod.rs`、`bridge/reducer.rs`），必须在派发 Stage 2 之前由 S 修复。

F1–F6、F8 应用侧以及 30 分钟微调的**主体实现均已落地且方向正确**，无 P0；其余为 9 条 P2（不阻断）。

---

## 2. Checked Scope & SHA

| 项 | 结果 |
|---|---|
| 审查对象 | `wo/205b-f1-f7-shared-prep` @ **`abf339bbf232a5c53dde019291d567c4d997becf`**（`git rev-parse HEAD` 一致） |
| 基准提交 | `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`（一致） |
| 工作区状态 | `git status --short` 0 行（工作树干净，与 SHA 一致） |
| 冻结 Diff 一致性 | 本地 `git diff base..head` 与 `REVIEW_DIFF.patch` 逐字节一致，**仅首行多一个 UTF-8 BOM**（无内容差异） |
| 白名单 | 27 个变更文件 **全部** 位于 `crates/app-nsh/src/**`；`Cargo.toml`/`Cargo.lock`/`build.rs`/`third_party/**`/`crates/app/**`/`crates/core/**` 差异为空 → **合规** |
| 只读纪律 | 未修改任何文件、未运行 `cargo`（编译/测试结论沿用主监督串行结果 68 passed / 0 failed / 0 ignored、rustfmt exit 0） |
| 审查方式 | 全量阅读 27 个文件的最终内容 + 逐项对抗式推演（`RefCell` 重入、`Weak` 循环引用、退出竞态、死接口、owner 生命周期、跨模块契约），并对照 `crates/core` 只读契约与 `.workorders/nsh-upstream-ref` 的 `dynamic`/`effect`/`batch`/`on_key_with`/`window.content` 语义核实 |

---

## 3. P0 / P1 Findings

### P1-1（F7）冷启动 `vw>=1560 && has_pending` 右栏自动展开在生产路径永不触发

**证据链**

1. `crates/app-nsh/src/store/mod.rs:436-442`
   ```rust
   match right_panel_override {
       Some(true)  => layout.ensure_right_panel_visible(initial_width),
       Some(false) => layout.close_right_panel(initial_width),
       None        => layout.close_right_panel(initial_width),   // 441
   }
   ```
2. `crates/core/src/layout.rs:795-804`：`close_right_panel(vw)` 在 `vw >= DRAWER_BREAKPOINT(760.0)` 时**写死** `self.right_panel_user_open = Some(false)`（只有 `< 760` 才仅清 `active_drawer`）。
3. 生产默认：`config.rs:89,103` → `width = 1440.0`、`right_panel_override = None`；`shell/mod.rs:238-243` 传 `snapshot.right_panel_override.or_else(|| scenario.default_right_panel_override())`，真实 DB 路径默认场景 `ReplayScenario::DefaultWorkbench` → `default_right_panel_override() == None`（`crates/core/src/replay.rs:86-91`）。因此生产必然走第 441 行，`initial_width=1440 ≥ 760` → `right_panel_user_open = Some(false)`。
4. `crates/app-nsh/src/bridge/reducer.rs:1688-1705` → `maybe_apply_cold_start_right_panel` 读 `ui.layout.borrow().right_panel_user_open`（1699 行）得到 `Some(false)`，而 `shell/layout.rs:100-108` 的 `should_auto_open_right_on_cold_start` 首条判据就是 `user_override.is_none()` → **恒为 false**。全仓库再无任何位置把 `right_panel_user_open` 复位为 `None`（已 grep 确认）。

**后果**
- 宽屏（≥1560 DIP）+ 存在待处理审批的冷启动不再自动打开右栏；相对基线（`K/layout.rs:521-522,573` 在 ≥1200 且非空态自动展示）是**行为回归**，用户看不到待处理项。
- `cold_start_auto_open_checked` / `should_auto_open_right_on_cold_start` / `COLD_START_AUTO_OPEN_RIGHT_MIN_WIDTH` 在真实路径上是**未接线死接口**（正是任务书要求重点警惕的一类）。
- 现有单测 `bridge/mod.rs:2052`（`UiStore::new(..., 680.0, ..., None, ...)`）在 680 DIP 下 `close_right_panel` 不写 `Some(false)`，且只断言 `should_auto_open_right_on_cold_start(1600, true, None)` 的纯函数，**绕过了真实 UiStore 路径**，因此未暴露该缺陷。

**最小修复建议（两行级）**
- `store/mod.rs:441`：`None` 分支不要调用会记录“用户意图”的 `close_right_panel`，改为只保持初始关闭而不写用户覆盖位，例如：
  ```rust
  None => {
      // 无 CLI/用户覆盖：初始关闭但不记为用户意图，留给一次性 1560/pending 判断
      layout.right_panel_narrow_suppressed = false;
      layout.right_panel_user_open = None;
      if initial_width < 760.0 { layout.active_drawer = None; }
  }
  ```
  （或给 `LayoutState` 增加 `start_right_panel_closed(vw)` 之类的非意图关闭入口；`ensure_right_panel_visible` 仍用于真实打开。）
- 同时补一条**端到端**回归：`UiStore::new(1600.0, None)` → 推入 `InitialStateLoaded(pending>0)` → 断言 `right_panel_open == true`；`vw=1440` 或 `pending==0` 或 `right_panel_override=Some(false)` → 断言仍为 `false`。
- 修复后 `store/mod.rs` / `bridge/reducer.rs` 公共散列会变，需在冻结提交里一并记录。

---

## 4. P2 Notes

1. **`reduce` 早期 `return` 会跳过 `NotifyObservers`**（`bridge/reducer.rs:302,398,403,1204`）。`ThreadSelected` 过期分支、`SearchResults` 不匹配/面板已关分支、`RemoteThreadOpened` 过期分支直接 `return`，末尾 `if let Some(ev) = observer_clone { effects.push(NotifyObservers) }` 不执行 → Stage 2 用 `register_event_observer` 注册的观察者会静默漏掉这些事件。当前 208 只关心 `NextPromptsReady` 等不走的路径，故不阻断；建议改为不 return（用 `if/else`）或 return 前 push observer。
2. **退出时 `DraftSaved` 结果与失败路径未“显式处理”**（`bridge/dispatch.rs:450` `Ok(_applied) => break`；`dispatch.rs:382` `core.try_send(SaveDraft)`）。`applied=false` 与 250ms 超时都不落任何告警/状态（好在也没有伪报“已保存”）；`flush_all_dirty_drafts` 用裸 `try_send` 绕过背压队列，队列满时该草稿既不进 waiter 也不留痕。建议：收集未确认的 `draft_key` 写入 `transient.startup_error`/stderr，并对 `SaveDraft` 失败回退一次 `dispatch_core_command`（`shutdown_closing` 已对该命令放行）。
3. **`latest_selection == None` 语义混淆导致空态抢焦点**（`bridge/reducer.rs:346-356` 与 `295-299`）。`UiIntent::NewThread`（`dispatch.rs` 中 `*ui.latest_selection.borrow_mut() = None`）表示“明确新建会话”，但 `is_none_or(...)` / `is_some_and(...)` 把 `None` 当作“无约束”。在 `active_thread_id == None` 的新建空态下，一条迟到的回退 `ThreadTailPageLoaded`（`K/command/agy.rs` 回退路径）会通过 `active_matches`，`apply_thread_tail_page` 把 `active_thread_id` 改成 A 并覆盖 composer 目标。建议给 `LatestSelectionTarget` 增加 `NewThread` 变体（或用 `thread_id: ""` 哨兵）区分“从未选择”与“明确新建”。
4. **`RowStore::protect_row` 无生产调用点**（`store/rows.rs:97`，仅测试使用）。驱逐只依赖 `transcript_loaded || !transcript.is_empty()` 的 resident 集合，流式行/有效 reveal 锚点的“保护”尚未接线；`207`/`210` 需显式调用并在冻结说明中写明（否则跨页 reveal 期间槽可能被回收）。
5. **`focus_consumers` 注册表无生产注册**（`contracts/ports.rs:298-330`、`bridge/dispatch.rs:1075`）。F6 循环已读可见区域并调用注册表，但 206/207/208 尚未注册消费者，因此“真实 focus 消费点”目前是空转（属 Stage 2 分工，记录即可）。
6. **右侧栏/顶栏/Rail 仍随无关摘要重挂载**（`shell/layout.rs:279-330,222-228,231-249`）。`docked_right_host`/`drawer_right_host` 的 `dynamic` 闭包内调用 `features::workspace::mount`，后者读取 `right_panel_route.get()` 与 `select_right_panel_badges`（待处理/改动计数），因此徽标计数变化也会重建 211 子树 owner；`rail_host` 随每次 resize 重建；`topbar_host` 随 `sidebar_rev`/`workspace_rev` 重建。核心三槽（`sidebar`/`transcript`/`composer`）已移出 `dynamic`（`layout.rs:210-212`），P1 级别的“三栏整体重跑”已消除，剩余为次要 owner 抖动。建议把 `mount` 包进仅依赖 `right_presentation`/route 的 `dynamic`，徽标读取放 `untracked`。
7. **`EffectRequest::Tray(TrayCommand)` 为死变体**（`bridge/reducer.rs:61`，从不构造，`apply_ui_effect_immediate` 里 `_ => {}` 丢弃）。建议删除或接线，避免误导后续实现者。
8. **延迟采样 `received_at`/`enqueued_at` 打点时机偏晚**（`bridge/pump.rs:137` 在归约循环内逐帧 `Instant::now()`）。整批 128 帧在同一时刻打点，`enqueued_at == received_at`，批内后段帧的延迟被系统性低估；`mark_render_latency_presented(_for_window)` 与 `ghost_presented_receipt` 也仍无生产调用者（`presented_at` 恒 `None`，`presented_count`/`max_present_us` 恒 0）。符合审计“先冻结接口/条件回执”的延后口径，但需在冻结说明里写明 `217`/`216` 必须补真实入队时刻与窗口帧回执。
9. **`render_window_controls(theme, true, window_active, window_maximized)`**（`shell/topbar.rs:389`）仍硬编码 `resizable: true`。激活/最大化已绑定真实状态（审计点名的问题已修），仅提示该常量后续若需非可缩放窗需参数化。

（另记：`window/mod.rs:583-599` 的 `window_active` 影响图标色、`is_maximized` 切换 `□/❐`，`resolve_session_tab_title` 已解析可读标题并保留 `tab_key` 作键，`GTK4 · Translucent Tint`、抽屉消费 `GlassRole::Drawer`、`runtime.rs:260-279` 注释均已到位。）

---

## 5. F1–F8 Closure Matrix

| 项 | 状态 | 核查要点（含证据行） |
|---|---|---|
| **F1** | ✅ 闭合 | `main.rs:84-85` 仅 Windows `tray_double_click: true`；`shell/mod.rs:296-309` App 根单一 `effect` 统一 `set_tray` + `sync_quit_mode_for_lifecycle`，`grep set_tray` 仅剩此处与 `window/tray.rs`（窗口关闭回调/dispatch/reducer/pump 竞争性注册已全部移除）；`bridge/dispatch.rs:1184-1208` 隐藏态关 1002 先置 `workbench_open=true`/`main_window_hidden=false` 再撤托盘；`shell/mod.rs:380-400` 隐藏分支先 `flush_all_dirty_drafts` 再更新信号。 |
| **F2** | ✅ 闭合 | `contracts/intent.rs:44-90` 完整 `DraftMutation`（正文/引用/批注含 note/图片/文件/条件清除）+ `DraftSubmitSource`；`dispatch.rs:522-640` 单写者 `apply_draft_mutation`（版本校验 + `mark_draft_dirty` + `SaveDraft`）；`reducer.rs:423-436` 真实处理 `DraftSaved`，`store/mod.rs:604-637` 记录 `(version, applied)` 水位并唤醒 waiter；`dispatch.rs:1580-1671` `build_submit_command` 分离 Direct/Queued（`__queued__:` 前缀）/Steer，远端无 `thread_id` 走 `CreateRemoteThread` 且校验 `host_id`+`shared_workspace_id`、拒图片并保留草稿，文件按 `compose_prompt_with_file_paths` 旧规则并入；`contracts/ports.rs:145-215` `PreflightReviewPort` fail-closed（有批注无复查器→`Blocked`，`dispatch.rs:1280-1306` 拒发并保留完整草稿）。 |
| **F3** | ✅ 闭合（P2-2） | `dispatch.rs:133-152` 存在未受理写命令时后续写命令强制入队尾（不 `try_send` 插队）；`dispatch.rs:220-310` 耗尽保留完整 `UiCommand` 于 `exhausted_backpressure`、停止空转、`RetryExhaustedCommands`/`CancelBackpressuredCommand`；`dispatch.rs:155-176` Toast 同时带文本按钮+`ToastActionIntent`+`schedule_toast_expiry`，`pump.rs:1030-1060` 单次 timer 调 `prune_expired`；`pump.rs:993-1028,1074-1113` `Weak<UiStore>` + `ui.app_owner` 驱动；`dispatch.rs:311-490` 统一退出：封新命令→`try_borrow_mut` 刷流→全脏 owner `SaveDraft`→泵存活期等匹配 `DraftSaved`（≤250ms）→`shutdown_closing` 信号触发根 effect 撤托盘→`request_shutdown`→后台线程 `shutdown_core` 等待→`desktop::quit()`。 |
| **F4** | ✅ 闭合（P2-1/P2-3） | `store/mod.rs:113-140` `ActiveSearchRequest`/`ActivePageRequest`/`LatestSelectionTarget`；`reducer.rs:390-420` Palette 结果只进 `transient.palette_search_results`、过期/关面板丢弃；`reducer.rs:343-387` 非当前目标 `ThreadTailPageLoaded` 只更新摘要+标 `needs_page_reload`；`recovery.rs:186-252` `RecoveryCommand{generation,target}`+`is_command_valid`，`pump.rs:184-197,489-497` 新代 `Lagged` 清空同批旧代 `recovery_commands`/`post_ack_commands` 并在派发前二次校验（`outcome.commands` 正常副作用保留）；`recovery.rs:255-275,330-405` 目标即时更新、仅匹配当前目标才 `finish_recovery`、失败/断连可见错误退出；`ingress.rs:17` + `pump.rs:865-901` 一次性 6s 看门狗查 `is_running()` 并单次重取。 |
| **F5** | ✅ 闭合（P2-4/P2-5） | `reducer.rs:626-653` `InteractionResolved` 用返回索引取**真实 `item.id()`** bump `meta_rev`；`reducer.rs:709-736` `TurnStopped` 逐个工具行 item_id；`reducer.rs:1399-1432` 远端 interaction 同法；`reducer.rs:339-385,1270-1290` 同键页替换走 `refresh_mounted_threads`；`store/rows.rs:131-166` `bump_content/bump_meta` 仅更新已挂载槽（无 `create_root` 凭空建槽）；`store/mod.rs:672-690` 展示目标含 `viewing_archived_thread`；`store/mod.rs:727-760` 驱逐非驻留线程槽；`contracts/ports.rs:349-380` `CardTargetContext` 接入 `CardRenderPort` 两入口（`features/cards` 占位签名已同步）；`ports.rs:404-430` `MessageHostContext`（`RowKey`/`content_rev`/同一 `TextViewAnnotations`/`wrap_table_scroll_with_viewport_hook`/`open_lightbox`/`restore_focus`/`reveal_request_id`/`reveal_cancelled`）与 `intent.rs:155-162` `RevealAnnotationRequest{host_id}` 冻结。 |
| **F6** | ✅ 闭合（P2-5） | `shell/mod.rs:174-181` 真实 DB 走 `empty_for_persistence()`；`reducer.rs:183-206,214-235` `pending_initial_hydration` 期间不裁剪标签，`PinnedThreadsHydrated` 后统一校准且仅在权威 store 非空时写回；`reducer.rs:283-300,355-365,1225-1232` 创建/选择/远端打开对称写回 `open_session_tab_preference`+`set_session_tab_active_preference`；`intent.rs:164-217`+`dispatch.rs:1158-1478` 字段级 `UiPreferencePatch`、`SetWatchdogConfig` 仅变化时下发、`SetThemeMode` 单一来源；`shell/mod.rs:344-368,437-470` Settings 真实 `WindowRef` + content 挂载确认 `finish_open` + `restore/show/focus` 复用 + Esc/`mod+w` 预留 `214` 拦截；`shell/mod.rs:141-148,311-327` 5s 门控采样，`reducer.rs:783-880` 摘要 digest 变化过滤。 |
| **F7** | ⚠️ **未闭合（P1-1）** + P2-6/P2-9 | 已达标：640–759 抽屉可达（`dispatch.rs:750-775` `ensure_right_panel_visible`+`compute_shell_metrics`，`shell/layout.rs:105-108` 断点，测试 2072-2079）、CLI `--tab` 透传（`store/mod.rs:436-452`）、三栏核心槽移出 `dynamic`（`layout.rs:210-212`）、`overlays.rs` 三独立全窗宿主+`PointerEvents` 约定、`esc_stack.rs:96-135` 与 `shortcuts.rs:76-99` 纳入 lightbox/scratchpad/import、共享文件 11 处 `<15px` 全部清零（`topbar.rs` 统一 `ui_sm_size.max(15.)`、`window/mod.rs:654`、`features/sidebar/mod.rs:38`，已全量 grep 无残留）。**未达标：冷启动 1560/pending 自动展开见 P1-1。** |
| **F8（应用侧）** | ✅ 闭合（P2-8） | `contracts/viewport.rs:54-120` `GhostPresentReceipt` + `GhostPresentTracker` 严格区分候选/已呈现（未确认不接管 Tab）；`viewport.rs:196-334` `RenderLatencySample{min_seq,seq,received_at,enqueued_at,reduced_at,presented_at,window_id,flush_kind}` + `RenderLatencySummary`（`dropped_samples`/`unpresented_buffered`/`max_*_us`）+ 流式 `RenderLatencySink` + 按 `window_id` 回填；`pump.rs:669-740,777-808` 普通/边界/尾刷三路统一记录；`pump.rs:118-243,1129-1155` 预算含归约时间、余帧按序 `push_front` 回本地 FIFO、`timer(1ms)` 让出（隐藏窗可驱动）；`platform_open.rs:691-880` `local_now_ymd_hms`/`unix_secs_to_local_ymd_hms`（Windows `GetLocalTime`/`FileTimeToSystemTime`+`SystemTimeToTzSpecificLocalTime`，Unix `localtime_r`）。 |
| **30 分钟微调** | ✅ 闭合 | `shell/mod.rs:105-115,795-820` 裸 `q/a/b` 仅在 `has_clearable_selection && !composing && !text_input && !blocking_modal` 时由 `effect` 条件绑定（NSH `on_key_with` 按 `Owner::current()` 注册，effect 重跑即注销旧 run owner，已核对 `nsh-core/element/ambient.rs:2134`）；`topbar.rs:96-102,389` 真实激活/最大化 + 可读标题（保留 `tab_key`）；`window/mod.rs:136` GTK4 文案、`layout.rs:333-337,358-365` 抽屉 `GlassRole::Drawer`；`runtime.rs:260-279` 返回值语义注释。 |

---

### 放行建议

- 请 S 仅修 **P1-1**（`store/mod.rs:441` 初始关闭不得写 `right_panel_user_open = Some(false)`）+ 补一条走真实 `UiStore::new(1600, None)` → `InitialStateLoaded(pending>0)` 的冷启动回归，重跑 `rustfmt`/`cargo test -p workbench-app-nsh`，发布新 SHA 与公共文件散列；P2-1/P2-2 建议顺手在同一提交内处理（改动极小且都在冻结文件里，避免 Stage 2 回改）。
- 本报告结论仅针对 `abf339bbf232a5c53dde019291d567c4d997becf`；未运行任何编译/测试/GUI 验证，运行期结论以主监督串行记录为界。
