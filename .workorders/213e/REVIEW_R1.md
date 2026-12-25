Verdict: approve_with_notes
P0: 0 / P1: 0 / P2: 7

# WO-213e · 审查报告 R1（`F-Wave2B` 辅助面板与输入区队列全量闭环）

- **审查官**：`R-213e`（pi / office/group/deepseek-flash / high，独立只读审查）
- **审查对象**：`wo/213e-wave2b-aux-composer-closure`，`7b83f4245ba6be6f30427781d04d637ed8e384c3..e213f97eed4555a5054828fc2c14698c28a6db2d`（3 个提交：`e061ff3`、`d42a065`、`e213f97`）
- **工作树**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213e-wave2b-aux-composer-closure`（HEAD `e213f97`，`git status --short` 干净）
- **依据**：`.workorders/213e/DISPATCH.md`、`.workorders/F-Wave2B/AUDIT_REPORT_R1.md`、以及本仓库 `contracts/ports.rs` / `store/mod.rs` / 213b 合入的父层契约
- **本人执行的动作**：纯静态只读比对（`git diff`、`git show`、源码阅读）、`rustfmt --edition 2024 --check`（11 文件，exit=0）、`git diff --check`（exit=0）。**未运行任何 `cargo` / `rustc`，未修改任何业务源码**，唯一写入为本报告。S 提供的 `cargo check`（0 告警）与 3/3 轮 `276 passed / 0 failed` 引用为外部证据，不重复计为本人复跑结果。

---

## 1. 白名单与红线

| 检查项 | 结论 | 证据 |
| --- | --- | --- |
| 改动范围 | **通过** | `git diff --name-only` 共 11 个文件，全部落在 `crates/app-nsh/src/features/auxiliary/**`（4）与 `crates/app-nsh/src/features/composer/**`（7）内，零越界（未触 `contracts/`、`store/`、`bridge/`、`shell/`、`features/{sidebar,transcript,cards,message_extras,workspace,commands}/**`） |
| 工作树干净 | **通过** | `git status --short` 无输出 |
| 生产代码显式失败调用 | **通过** | 9 个改动生产文件（`auxiliary/{btw,mod,scratchpad}.rs`、`composer/{dock,mod,popovers,preflight,queue,state}.rs`）逐文件检索 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`：0 命中；仅 `tests.rs` 允许使用 |
| 格式 | **通过（本人独立复核）** | 11 文件 `rustfmt --edition 2024 --check` 退出码 0；`git diff --check` 退出码 0 |
| 编译 / 测试 | **引用 S 结果** | `cargo check -p workbench-app-nsh --bins --tests --locked` 0 告警；`cargo test` 连续 3/3 轮 276 passed / 0 failed |

---

## 2. 逐条闭环核对（6 项 P1 + 1 项 P2）

### P1-01（208 侧）— 队列项预检身份登记 + 多 owner / 队列并发等待槽隔离 · **闭环**

- **多槽结构**：`composer/state.rs:197` 将单一 `Option<PendingSubmitSnapshot>` 升为 `pending_preflight_submits: BTreeMap<u64, PendingSubmitSnapshot>`（按 `request_id` 索引）；`insert_pending_preflight()`（`state.rs:469`）先按 `(draft_key, source_queue_id)` 精确淘汰同键旧槽并返回被淘汰 `request_id` 列表；`PendingPreflightKey`（`state.rs:28-43`）与 `pending_preflight_for_key()` 提供复合键查询。实时草稿 `(dk, None)` 与同一草稿上的队列项 `(dk, Some(qid))`、以及不同 owner 的队列项可同时驻留互不覆盖。
- **身份上下文登记**：`composer/preflight.rs:48` `register_preflight_ctx_for_request()` 在调用 reviewer **之前**（`preflight.rs:176-177`）经 `ui.register_preflight_context(PreflightRequestContext{request_id,draft_key,draft_version,queue_item_id,annotations_fingerprint})` 登记；`queue_item_id_for_context()` 对 `Queued{queue_item_id}` 直取，对 `Direct/Steer` 带 `source_queue_id` 时归一为 `q-{id}`（与 `queue.rs:114` 一致）。reviewer 若改写 `request_id`，NeedPage/Loading 两个分支都会清旧 ctx 并以新 id 重登记（`preflight.rs:229-234, 281-286`）。
- **终态清理**：`cleanup_removed_preflight_contexts()`（`preflight.rs:64`）统一逐 id `remove_preflight_context` 并收敛 `ui.pending_preflight_review`；覆盖路径包括：`Ready`/发送完成（`preflight.rs:210-214, 553-556, 717-742, 861-886`）、`StaleLocked`/`Blocked`（`preflight.rs:341-358, 380-388, 574-586, 640-647, 809-857`）、队列暂停/停止（`dock.rs:2384-2398`、`mod.rs:263-308,390-452`、`queue.rs:768-793`）、队列移除/编辑（`queue.rs:456-470`）、归档/远端主机移除/吊销（`mod.rs:398-402, 411-426`）、二次预检非 Ready（`preflight.rs:753-858`）。
- **`PreflightRevalidateNotice` 精确命中**：`preflight.rs:420-433` 改为 `get_mut(&notice.request_id)?`（未命中直接忽略），保留 `revalidated_once` 单发门 + `draft_key`/`draft_version` 双校验。队列项分支（`preflight.rs:443-476`）只核对队列项是否仍在队且 payload 未改、owner 未暂停/停止（自动出队再加 `can_auto_dequeue_owner`），**不再比对已清空的实时草稿**；已被移除则静默清槽返回 `None`，暂停/停止则清槽返回 `Blocked`（保留排队消息），零误发。实时草稿分支（`preflight.rs:477-499`）保留 active owner + 版本 + annotations 三重核对。
- **双槽（消息缺页 + Diff 异步）续验**：`merge_preflight_outcomes` 优先级 `Blocked > StaleLocked > NeedPage > Loading > Ready`；任一槽先回通知时 `handle_preflight_revalidate_notice` 用原始不可变快照重跑复合 reviewer，若另一槽仍 `Loading`/`NeedPage`，`rearm_pending_slot_for_continuation()`（`preflight.rs:655-678`）把 `revalidated_once` 复位（同 id）或迁移槽位并重登记 ctx（换 id），保持等待；任一槽 `Blocked`/`StaleLocked` 直接收口零发送；双槽均 `Ready` 才进入 `dispatch_send_draft_checked` 恰好发送一次（`preflight.rs:552-566`）。`dispatch_send_draft_checked` 的二次预检 `PendingPreflight` 分支也改为 `insert_pending_preflight` + 淘汰 id 的 ctx 清理（`preflight.rs:757-806`）。
- **测试**：`composer/tests.rs:4952 wo213e_p1_01_concurrent_multi_owner_and_live_plus_queued_preflight_slots_and_context_lifecycle` 用 3 个并发槽（队列 A / 实时 A / 队列 B）实测共存、`PreflightRequestContext` 三元字段逐一断言、停止 B 只清 B、通知顺序发送各恰好一次。

### P1-02（212 侧）— 合成引用常量与 `contracts/ports.rs` 对齐 · **闭环**

- `auxiliary/btw.rs:32,39` 改为 `BTW_CONCLUSION_TARGET_ID = SYNTHETIC_QUOTE_BTW_CONCLUSION`（`"btw-conclusion"`）；`auxiliary/scratchpad.rs:32,44` 改为 `SCRATCHPAD_QUOTE_TARGET_ID = SYNTHETIC_QUOTE_SCRATCHPAD_NOTE`（`"scratchpad-note"`）。
- `BtwSessionState::build_conclusion_quote_annotation()`（`btw.rs:573-594`）新增空 `annotation_id` 与空结论双重守卫，保证非空 `id`、`0 < len` 区间、非空 `quote`；`alloc_cite_annotation_id` 提供非空唯一 id。`build_quote_note_intent()`（`scratchpad.rs:1492-1500`）对 `content.trim()` 判空在前，`0..quote.len()` 区间合法。
- 测试：`auxiliary/tests.rs:1702` 断言两常量等于契约常量，并分别用 `is_known_synthetic_quote_annotation` 通过两类生产生成的 `DraftAnnotation`。
- **跨工单提示**：`features/message_extras/preflight.rs` 的 210 侧（本 HEAD 仅跳过 `workbench-btw-conclusion`）不在 213e 白名单，需 `213d` 落地（见 §4 N1）。213e 侧契约对齐无误。

### P1-04（212 侧）— 单消费者统一接收 `ACTION_ENQUEUE_BTW_SELECTION`，彻底移除回退最后一条消息 · **闭环**

- `extract_fallback_selection_from_active_thread` **已完整删除**（全仓 grep 仅剩 `btw.rs:1206` 的 `build_main_thread_context_snapshot`，那是明确点击发送时冻结旁白上下文，与选区回退无关）。
- `auxiliary/mod.rs:519-521` 新增 `domain == ACTION_DOMAIN_AUXILIARY && action == ACTION_ENQUEUE_BTW_SELECTION` 单入口，走 `enqueue_btw_selection_payload()`（`mod.rs:377-438`）：优先 `BtwSelectionPayload::decode`，兼容旧 `aux-212 / enqueue_btw_selection` JSON；要求 `item_id`/`selected_text` 非空且 `start_utf16 < end_utf16`，用载荷 `(host_id, shared_workspace_id, thread_id)` 经 `resolve_scope_from_btw_payload()` 精确解析目标 scope（本地/远端/新草稿），**只入队一次并打开 `/btw` 队列，不触发任何 `AskBtwSideExplain`**（`enqueue_selection()` 仅 `ensure_session` + `mode=Queue`）。
- 裸 `TriggerSelectionAction(SendToBtw)`（`mod.rs:446-503`）：无 `pending_selection` 且非刚由 custom 动作入队时，**不再臆造选区**，仅打开 `/btw` 队列并给出「当前未选中文本」提示；`pending_selection` 仅作为旧生产者（测试/历史）兼容路径保留，生产代码中已无写入方。
- 双消费规避：207（先在广播中执行）嵌套派发 custom 入队后，212 的 `TriggerSelectionAction(SendToBtw)` 分支通过 `last_enqueue_toast_id == 当前 toast id && right_panel_open && route == Session(Btw)` 识别同一次广播并直接返回，不覆盖入队 toast、不重复入队（见 N6 关于该启发式的边界说明）。
- 测试：`auxiliary/tests.rs:1741` 构造旧消息 A 选区 + 尾部消息 B，断言精确入队 A（`target_item_id/source_start/source_end/quote`）、伴随的 `SendToBtw` 广播零重复入队、零网络请求；随后清队并裸按 B 键，断言不收集尾部消息 B、仅打开队列、无请求。

### P1-08（212 侧）— 草稿纸 450ms 防抖保存改挂稳定长生命周期 Owner · **闭环**

- `AuxController` 新增 `save_owner: Option<Owner>` 与 `pending_scratchpad_flush: Option<Spawned<()>>`（`mod.rs:53-59`），`new_with_owner()`（`mod.rs:77-90`）经 `ui.app_owner.run(|| (signal, signal, signal))` 构造三个细粒度信号并锚定稳定 Owner；`controller_or_lazy_init` 与 `install_with_persistence` 均传入 `cx.store.app_owner`（与 `bridge/pump.rs` 既有的 `app_owner.run(|| set_timeout(..))` 模式一致）。
- `schedule_debounced_scratchpad_flush()`（`scratchpad.rs:1664-1707`）先经 `resolve_scratchpad_save_owner()`（优先 live 的 `ctrl.save_owner`，回退 `ui.app_owner`）取得稳定 Owner，**先 cancel 上一个待定定时器**，再在 `stable_owner.run(|| set_timeout(450ms, cb))` 内建任务；已核实 NSH `set_timeout`（`third_party/nsh/nsh-core/src/element/ambient.rs:1770`）把任务挂在创建时的 `Owner::current()` 上，且 `spawn_future` 返回的 `Task` 为 `detached=true`（`task.rs:1214`），因此把 `Spawned<()>` 存入控制器不会被立即取消，显式 `Spawned::cancel()` 才取消（`ambient.rs:1664`）。
- 修订核对：定时器回调经 `run_debounced_scratchpad_flush_callback()`（`scratchpad.rs:1636-1662`）校验 `edit_revision == expected_rev && dirty`，过期定时器严格 no-op，不误写；回调内清空 `pending_scratchpad_flush` 并 `bump_scratchpad`；外部冲突/IO 错误经 toast 明示。
- 兜底：`shutdown_closing` effect（`mod.rs:176-195`）取消待定定时器并同步落盘 dirty（无冲突时）后 `bump_scratchpad`；`impl Drop for AuxController`（`mod.rs:117-124`）再次取消定时器并对 dirty 且无冲突状态兜底 `flush_now`。另把草稿纸附件选择框的 `spawn` 一并移入稳定 Owner（`scratchpad.rs:2393-2432`）。
- 测试：`auxiliary/tests.rs:1830` 在真实 `create_root` + 已退出初始 batch 的上下文中制造临时内层 Owner 并立即 `dispose()`，断言解析出的保存 Owner 仍 live、过期 rev 回调不写盘、最新 rev 落盘可读回、`shutdown_closing` 兜底落盘。

### P1-11（208 + 212 侧）— 草稿纸替换完整识别并清理已确认斜杠命令 + 明确告知不可持久化字段 · **闭环**

- **208 侧**：`composer/mod.rs:65-96` 新增 `ComposerDraftBridge` 实现 `ComposerDraftBridgePort`，`snapshot_for` 返回真实 `has_confirmed_slash`、`confirmed_slash_label`（`display_command()`）、`has_config_override`（model/thinking 覆盖）；`clear_extras_for` 精确删除该 `draft_key` 的 `confirmed_slash_by_draft` + `draft_model_overrides` + `draft_thinking_overrides`，有变更时 `runtime.bump_local()`。`composer/mod.rs:153-155` 在 `install(cx)` 中经 `cx.set_composer_draft_bridge(...)` 注册到共享 runtime。
- **212 侧**：`ComposerContentSnapshot::capture_for_target()`（`scratchpad.rs:606-649`）改为 `ui.composer_extra_snapshot(&draft_key)` 取真实扩展状态，写死的 `has_confirmed_slash: false` 已清除；`is_empty()` 纳入 `has_confirmed_slash` 与批注/引用计数，故「仅命令 / 仅批注 / 仅引用 / 混合附件」全部触发三选一冲突弹窗（`scratchpad.rs:573-585, 738-752`）。
- **清旧命令**：直接替换（`scratchpad.rs:3038-3041`）与弹窗解决（`scratchpad.rs:3371-3373`）两条路径在派发 `MutateDraft` 后都调用 `cx.clear_composer_extras(&draft_key)`，旧已确认命令与作用域覆盖不会残留混入新正文（实测 `composer_extra_snapshot("thr-1").has_confirmed_slash == false`）。
- **不可持久化告知**：`ScratchpadSendConflictState::non_persistable_warning()`（`scratchpad.rs:683-698`）按「有可保存正文/附件」与「仅命令/批注/引用」两种情形给出明确文案，并在弹窗卡片渲染（`scratchpad.rs:3173-3185`，`test_id=scratchpad-conflict-non-persistable-warning`）；仅不可持久项时隐藏「保存当前内容为草稿并替换（推荐）」按钮（`scratchpad.rs:3192-3216`），直接替换按钮文案改为「直接替换（移除当前命令、批注或引用）」；成功 toast 亦按 `(resolution, saved_prev, had_non_persistable)` 如实告知。
- **弹窗期间切换/取消**：`execute_send_conflict_resolution()`（`scratchpad.rs:3288-3392`）在 Cancel 时仅关闭弹窗返回 `false`（草稿/斜杠/笔记原样）；非 Cancel 时先比对 `current_target != conflict.target`，不一致则关弹窗 + 警告 toast 并完整保留原目标草稿（含斜杠）与原笔记；一致时才以**当前实时快照**重建替换意图。
- 测试：`auxiliary/tests.rs:1929`（仅命令 / 仅批注 / 仅引用 / 混合附件 + 备份范围 + 切会话 + 取消全矩阵）与 `composer/tests.rs:5214`（208 桥快照与按 key 精确清理）。

### P1-12（212 + 208 侧）— 3 个 `aux.*` 命令 + 3 个 Composer 菜单动作真正可执行 · **闭环**

- **212 侧**：`auxiliary/mod.rs:257-284` 抽出 `aux_palette_commands()`；`mod.rs:248-255` 改用 `cx.ports.palette_commands.register_with_handler(spec, ..)` 绑定 `execute_aux_palette_command()`（`mod.rs:287-303`），三个命令均通过 `handle_custom_aux_action` 走真实执行路径（open_btw / open_scratchpad / save_composer_to_scratchpad，后者实测把主输入框正文存入草稿纸并清空输入框）。`intent_handler` 同时补齐 `domain == "palette" && action.starts_with("aux.")` 兼容消费（`mod.rs:522-535`）。已核实 `palette.rs:1601-1608` 对 `RegisteredCommand` 先调用 `palette_commands.execute(cx, spec.id)`，命中 handler 即不再回退 `palette` 域意图。
- **208 侧**：`composer/mod.rs:578-628` 在 `domain == "composer"` 分支补齐四个动作：
  - `open_model_picker` / `open_thinking_picker` → `open_composer_popover()`（`popovers.rs:128-160` 新增显式打开入口，含互斥关闭 slash/mention、清防抖、清 `last_popover_close_at`、`bump_overlay_local` + `bump_local`）；
  - `open_agy_mode_picker` → 本地 agy（`!remote && !remote_new_draft && active_harness()==Agy`）打开 `ComposerPopoverKind::Permission`，否则给出明确 Info Toast（且 `open_composer_popover` 自身仍保留远端拒绝 Permission 的 P0-01 门禁）；
  - `focus_input` → 取 `focus_handle.input_ref` 调 `focus()`（无句柄时仍置 `focused=true`）、`bump_overlay_local`。
- 测试：`auxiliary/tests.rs:2224`（3 命令 `has_handler` + `execute` 端到端 + `palette` 域兼容）与 `composer/tests.rs:5276`（Model/Thinking/权限浮层、非 agy Toast、agy Permission、focus_input 与 `overlays.composer_focused`）。

### P1-15（212 侧）— 旁白流式增量请求级局部刷新，零整域重建 · **闭环**

- `AuxController`（`mod.rs:44-59`）把单 `local_rev` 拆为 `btw_structure_rev` / `btw_stream_rev` / `scratchpad_rev`，并提供 `bump_btw_structure` / `bump_btw_stream` / `bump_scratchpad`。全仓 grep 确认无任何外部消费者依赖被删除的 `AuxController.local_rev`。
- 事件观察者（`mod.rs:203-231`）：`BtwExplainDelta`（仅 `Applied`）只 `bump_btw_stream()`；`BtwExplainFinished` 才 `bump_btw_structure()`。已核实 213b 的 reducer 对 `BtwExplainDelta` 只置 `dirty.btw_stream`（不置 `dirty.aux`），因此 `aux_rev` 也不递增。
- `btw.rs:1412-1420` 外层 `render_btw_view` 只订阅 `aux_rev` / `active_thread` / `composer_rev` / `workspace_rev` / `theme_mode` / `btw_structure_rev`，**不订阅 `btw_stream_rev`**；`btw.rs:2270-2333` 仅 `msg.streaming` 的当前回答正文以独立内层 `dynamic` 订阅 `store.signals.btw_stream_rev` + `ctrl.btw_stream_rev` 并重读该消息实时内容；历史/已完成消息降级为静态叶节点（零逐增量重建）。
- `scratchpad.rs:1708-1717` `render_scratchpad_view` 外层只订阅 `scratchpad_rev`、`theme_mode`、`overlay_rev`（已完全移除 `aux_rev` 与本地 `local_rev`），旁白增量不会重建草稿纸。
- 测试：`auxiliary/tests.rs:2308` 用真实 `reduce + commit_dirty + apply_ui_effect_immediate`（后者会触发 `NotifyObservers → ui.event_observers.notify`，确系真实观察者路径）连续推送 50 次 `BtwExplainDelta`，断言 `btw_structure_rev` / `scratchpad_rev` / `aux_rev` 递增 **0**、`btw_stream_rev` 精确 `+50`、流式叶 effect 至少触发 50 次、累计内容含首尾片段；结束时 `Finished` 触发结构刷新且草稿纸仍 0 次。

### P2-01（208 侧）— 移除重复补页发起方，保留有界终态 · **闭环**

- `composer/preflight.rs` 已删除收到 `NeedPage` 后二次派发 `LoadOlderTranscript` 的整段代码（含不再需要的 `DEFAULT_TRANSCRIPT_PAGE_SIZE` / `PageConsumer` 导入），全文件仅剩声明 210 为唯一发起方的注释（`preflight.rs:271-273`）；composer 目录内 grep 无 `LoadOlder*` / `PageConsumer` 生产调用。
- 收到 `PreflightRevalidateNotice` 后 `Blocked` / `StaleLocked` / `Ready` 均在 `handle_preflight_revalidate_notice` 内立刻清槽 + 清 ctx（`preflight.rs:552-647`），`NeedPage`/`Loading` 仅 re-arm 不发送。
- 测试：`composer/tests.rs:5131` 断言 NeedPage 后发出的 Core 命令里不含 `LoadOlderTranscriptPage`、`PreflightRequestContext` 仍在、首槽 Ready 后保持等待、次槽 Blocked 后清槽清 ctx 且 0 发送。

---

## 3. 测试覆盖清单（对照 DISPATCH「单元测试要求」1–7）

| 要求 | 覆盖用例 | 结论 |
| --- | --- | --- |
| 1. P1-01 & P2-01 | `composer/tests.rs:4952`、`composer/tests.rs:5131` | 覆盖多 owner/实时+队列并发、ctx 生命周期、暂停/停止清理、无重复 `LoadOlderTranscript`、双槽双终态 |
| 2. P1-02 | `auxiliary/tests.rs:1702` | 两类常量一致 + `is_known_synthetic_quote_annotation` 通过 |
| 3. P1-04 | `auxiliary/tests.rs:1741` | 旧消息 A 精确入队、尾部 B 不被收集、裸 B 键不收集不臆造、无自动发问 |
| 4. P1-08 | `auxiliary/tests.rs:1830` | 稳定 Owner 在内层 Owner 销毁后仍 live、过期 rev 不写盘、最新 rev 落盘、shutdown 兜底 |
| 5. P1-11 | `auxiliary/tests.rs:1929`、`composer/tests.rs:5214` | 仅命令/仅批注/仅引用/混合附件、切会话、取消、`confirmed_slash_by_draft` 清空、不可持久化文案 |
| 6. P1-12 | `auxiliary/tests.rs:2224`、`composer/tests.rs:5276` | 3 个 `aux.*` 经 `palette_commands.execute` 生效；4 个 composer 动作逐一断言 |
| 7. P1-15 | `auxiliary/tests.rs:2308` | 50 次真实 delta：`btw_structure_rev`/`scratchpad_rev`/`aux_rev` 各 0，`btw_stream_rev` +50 |

说明：全部 10 个 `wo213e_*` 用例位于本次 diff 的 `tests.rs` 内；S 的 3/3 轮 276 passed 覆盖到这些用例的编译与通过。

---

## 4. P2 观察项（不阻塞放行，建议记录跟踪）

- **N1（跨工单依赖，非 213e 缺陷）**：`P1-02`/`P2-01` 的端到端闭环依赖另外两路。本 HEAD 上 210 侧 `features/message_extras/preflight.rs:37,127` 仍只跳过 `workbench-btw-conclusion`，{`btw-conclusion`, `scratchpad-note`} 的放行需 `213d` 接入 `is_known_synthetic_quote_annotation`；211 侧 `features/workspace/diff_preflight.rs:904-942` 仍以实时草稿 payload 比对指纹并拒绝冷缓存队列项，需 `213c` 改用 `ui.preflight_context(request_id)`。213e 已按契约提前在 Reviewer 调用前登记 ctx（并在 revalidate 前补登记，`preflight.rs:512-515`），为 213c/213d 准备好前提；210 的 32 页预算跨续验不重置也属 `213d` 的 P2-01。
- **N2（UI 指示瞬时丢失）**：`cleanup_removed_preflight_contexts`（`preflight.rs:64-78`）在「被移除 id 恰为 `ui.pending_preflight_review` 当前值、但仍有其它 pending 槽」时会清空 `ui.pending_preflight_review`，剩余等待项的横幅指示可能消失（不影响发送语义与 revalidate 列表，仅 transient 展示）。建议后续让 `pending_preflight_review` 也按 request_id 多槽或仅在无等待时清空。
- **N3（防抖语义）**：`schedule_debounced_scratchpad_flush` 改为「先 cancel 旧定时器再重排」，而 `LiveAuxSlotPort::render_scratchpad_panel`（`mod.rs:762-780`）每次重绘都调用一次。若右侧面板遭遇 <450ms 节奏的无关重绘（如高频 `transient_rev`/`workspace_rev`），落盘会被持续顺延，仅在静置 450ms 后保证写入。这相较修复前（内层重绘直接取消且不再补排）是严格改善，且主流 streaming 增量不会 bump 上述信号，暂不影响正常场景；建议后续把「重排」改为仅在 `edit_revision` 变化时才重置定时器。
- **N4（配置覆盖未告知）**：`ComposerContentSnapshot.has_config_override` 已被采集，但 `evaluate_send_draft_to_composer` / `is_empty()` / `non_persistable_warning()` 均未使用它；替换时 `clear_extras_for` 会连带清除该目标的 model/thinking 覆盖但不提示。DISPATCH 仅要求改写命令/批注/引用文案，故不构成违约，留作 UX 一致性跟踪。
- **N5（偏移单位）**：`enqueue_btw_selection_payload` 把 `BtwSelectionPayload.start_utf16/end_utf16` 原值写入 `BtwSelectionInput.source_start/source_end`。该字段在 `to_jump_annotation()`（`btw.rs:186-194`）中会成为 `DraftAnnotation` 的 `source_start/end`，而 210 侧按 UTF-8 字节区间解释原文。当前生产路径未直接消费 `to_jump_annotation()`（仅去重比较使用该对数字），故无现网影响；若后续接入旁白队列跳转高亮，需先做 UTF-16→UTF-8 边界换算。
- **N6（去重启发式边界）**：`TriggerSelectionAction(SendToBtw)` 分支用 `last_enqueue_toast_id == 当前 toast id && route == Session(Btw)` 判「同一次广播已由 custom 动作入队」。在同步广播内可靠；但若入队 toast 在两次动作之间已过期/被替换，可能重复弹一次「未选中文本」提示；反之，独立触发的 custom 入队后该 toast 仍为当前且面板停在 Btw 时，紧接着的裸 B 键会被静默吞掉「未选中」提示。建议 207/212 后续改为显式同批次标记而非 toast id 反推。
- **N7（测试边界）**：P1-08 的头less 用例验证了 `resolve_scratchpad_save_owner` 与 `run_debounced_scratchpad_flush_callback` 的分离契约，但未在真实 NSH OS 引擎中等待 450ms 定时器（`try_os().is_none()` 时函数直接返回）。建议按终审复验矩阵第 4 项在实机做一次「输入—静置—读盘」一次观测。

---

## 5. 裁决

**Verdict: approve_with_notes** —— 0 P0 / 0 P1 / 7 P2（均为观察项，无阻塞）。DISPATCH 要求的 6 项 P1 与 1 项 P2 在 213e 的白名单范围内均已实质闭环，逻辑自洽、无并发槽覆盖、无旧消息回退收集、无 NSH 内层 Owner 丢稿路径、无替换后残留已确认斜杠命令、无旁白增量整域重建、无重复补页；白名单与显式失败调用红线均通过，`rustfmt --check` 本人独立复核 exit=0。建议 S 在合并 `213c`/`213d` 后按终审复验矩阵做一次跨模块整合回归，并跟踪 N1–N7。
