REVIEW 208 0dc79a6f5b9fa1c27153d38cf4f1c35e3de4c5ea request_changes

# 工单 208（Wave 2A `features/composer/**`）Round 2 增量复审报告

- 工单：`208`
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__208-feature-composer`
- 分支：`wo/208-feature-composer`
- 被审精确 HEAD：`0dc79a6f5b9fa1c27153d38cf4f1c35e3de4c5ea`
- 前序被审 HEAD：`b7e6513724d6f3b650c116eeae6452ef720e5f8b`
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查人：`R-208`（Round 2 只读增量复审；未运行任何 `cargo` / `rustc`，未修改任何业务源码）
- 范围核验：`git diff --name-status <base>..HEAD` 严格限定 `crates/app-nsh/src/features/composer/**` 12 文件，0 触碰 42 份冻结父文件；`git status --short` 干净。`git diff --stat b7e6513..0dc79a6` 与 S 提供的 12 文件增量统计一致。S 报告的 `rustfmt --check exit=0`、`cargo check` 0 warnings、3/3 `cargo test` 128 passed 仅采信为环境事实，本轮未重复执行编译。

## 最终裁决

**`request_changes`**

Round 1 的 5 项 P1 中，P1-1、P1-3、P1-5 已按目标闭环；P1-2、P1-4 的核心隔离/门禁已实现，但两项修复各引入一个新的 P1 实质回归：
1. **P1-R2-1**：对既有本地线程只发送半量 `UpdateThreadConfig`（`model_id` 与 `thinking_level` 二选一为 `None`），而 Core 的 SQL/模型更新对两个字段是无条件覆盖 → 选择模型会清空线程 `thinking_level`，选择思考会清空线程 `model_id`，模板只带一个字段时同样清空另一个字段；
2. **P1-R2-2**：`CoreEvent::DraftSaved` 被当作外部草稿变更而调用 `invalidate_ghost_on_owner_or_draft_change()`；但 `SaveDraft` 在每次草稿编辑后都会发送并由 Core 回发 `DraftSaved`，导致每次击键的落盘回执都清空刚算好的 Ghost 计划与呈现回执 → Ghost 预测在正常输入中闪烁/消失，且无重算 effect 恢复。

上述两项需修复并补回归测试后再复审。

---

## 一、Round 1 P1 逐项复核

### 1. R1 P1-1 `/`、`@` 真实事件时序触发 —— **闭环（有轻微 P2 注记）**

- 核查 `dock.rs:401-446`：`handle_composer_text_change` 用 `last_observed_draft_text` + `estimate_post_edit_cursor_utf16` 在 ChangeText 阶段估算编辑后光标并写入 `st.selection`，派发 `MutateDraft::SetText` 后立即更新 `/`、`@` 触发与 ghost。
- 核查 `dock.rs:449-472`：`handle_composer_selection_change` 在真实 `SelectionChange` 到达后更新选区、`bump_layout_rev()`，并以真实 `sel.end` 重算 `/`、`@` 触发与 ghost；光标移出触发 span 会关闭浮层。
- 新增测试 `slash_and_mention_trigger_real_nsh_event_order_change_then_selection`（`tests.rs:1710-1774`）按真实平台顺序（先 ChangeText 后 SelectionChange）验证单个 `/`、`@` 立即开浮层、逐字符 `/review`、光标移出关闭、IME 组合短路。
- **P2 注记**：`estimate_post_edit_cursor_utf16` 在重复字符中间插入（如 `aa` → `aaa`）会估算偏差，且 `last_observed_draft_text` 不随程序性草稿变更（发送清稿、slash accept 剥离文本等）更新；当前依赖紧随其后的 `SelectionChange` 纠正。建议在程序性 `MutateDraft` 时同步 `last_observed_draft_text`，或直接用 `SelectionChange` 作为触发/分词的唯一真值并补重复字符回归用例。

### 2. R1 P1-2 模型/思考/模板按 `draft_key` 隔离与 config 下发 —— **未闭环（新 P1 回归，见 P1-R2-1）**

- 已确认完成的部分：
  - `state.rs` 将全局 `template_override_model/thinking` 替换为按 `draft_key` 键控的 `draft_model_overrides` / `draft_thinking_overrides`；`snapshot_active_composer_target`（`dock.rs:204-225`）按当前 `draft.draft_key` 取覆盖，且优先活动线程自身 `model_id`/`thinking_level`；切换线程不再泄漏。
  - `popovers.rs:516-575/588-647` 与 `slash.rs:410-450` 已对远端既有线程下发 `UpdateRemoteThreadConfig`、本地既有线程下发 `UpdateThreadConfig`，并新增跨线程/远端测试 `model_thinking_and_template_overrides_isolated_across_threads_and_dispatch_remote_config`（`tests.rs:1776-1927`）。
  - 远端已有线程省略字段时，对端 `peer_rpc.rs:703-745` 会用 `meta.model_id` / `meta.thinking_level` 补齐后返回完整响应；远端路径不会因半量请求丢字段。
- **但本地既有线程路径存在 P1 回归（P1-R2-1）**，见下节。

### 3. R1 P1-3 队列异步复查删改漂移守卫 —— **闭环**

- `queue.rs:340-366` 新增 `remove_queued_item_for_composer`：删除队列项时同步清除引用该 `queue_id` 的 `pending_preflight_submit` 并清理 transient；队列抽屉删除按钮（`dock.rs:1884`）与 `edit_queued_item_in_composer`（`queue.rs:405-415`）均改走该入口。
- `preflight.rs:327-360` 在收到 `PreflightRevalidateNotice` 时对队列来源快照校验 `queue.find_item(owner_key, qid)` 存在且 `item.payload == snapshot.payload`，不满足即清 pending 并返回 `None`；`Ready` 分支（`preflight.rs:408-422`）再次校验 `still_same` 后才 `remove_item` 并发送。
- 新增测试 `queued_item_deleted_or_edited_during_async_preflight_never_sends_on_ready`（`tests.rs:1929-2079`）覆盖删除、编辑回草稿、payload 原地变更三种漂移，断言迟到 `Ready` 零 `SubmitPrompt`、零 `SubmitAnnotatedPrompt`、零 `SubmitMediaPrompt`。

### 4. R1 P1-4 Ghost 真实 `owner`/`draft_rev`/`selection` 隔离 —— **部分闭环（新 P1 回归，见 P1-R2-2）**

- 已确认完成的部分：
  - `prediction.rs:830-915`：`can_accept_ghost_tab` / `accept_ghost_tab_with` 新增 `current_owner`、`current_draft_rev` 必需参数，强制校验 `plan.key.owner == current_owner`、`plan.key.draft_rev == current_draft_rev`、`plan.key.selection_utf16 == selection.end`；`PredictionInput.owner_matches` 在 `dock.rs:1450/1492` 由真实 owner 比较得出，不再恒真。
  - `dock.rs:1042-1057` ghost overlay 过滤 `plan.key.owner == cur_owner && plan.key.draft_rev == cur_rev`，并订阅 `active_thread` / `composer_rev`；`Read`/`State` 层 `ThreadSelected`/`ThreadCreated`/`RemoteThreadOpened`/`RemoteThreadClosed` 与 `ThreadArchived`/Peer 变更均调用 `invalidate_ghost_on_owner_or_draft_change`。
  - `state.rs:193-232`：`bump_layout_rev` 同时清空 `active_ghost_plan`/`pending_ghost_frame`/`ghost_tracker`；`on_caret_move`（`dock.rs:951-958`）与 `on_layout`（`dock.rs:1258-1282`）在布局变化后同步重算 plan；`can_accept_ghost_tab` 的几何失效由布局清理与 `is_presented_for` 复核。
  - `mod.rs:113-120` 注册 `set_ghost_present_receipt_hook`，`state.rs:493-520` `route_ghost_present_receipt_to_runtimes` 用 `try_borrow_mut` 把外部 `GhostPresentReceipt` 路由到匹配 `window_id` + 当前 `active_ghost_plan.key` 的 runtime 并调用 `confirm_presented`，不合成任何回执。
  - 新增测试 `ghost_tab_rejects_cross_thread_switch_draft_rev_drift_layout_bump_and_routes_present_receipt_hook`（`tests.rs:2081-2229`）覆盖外部回执 hook、错 owner、错 draft_rev、layout bump 失效、`ThreadSelected` 清理。
- **但 `CoreEvent::DraftSaved` 分支过度失效（P1-R2-2）**，见下节。

### 5. R1 P1-5 `Ctrl/Cmd+Enter` 基线语义与浮层拦截 —— **闭环**

- `dock.rs:346-381` 新增 `ComposerSubmitMode` / `SecondaryEnterAction` / `decide_secondary_enter_action`，与 GPUI `compose.rs:77-137` 对齐；`dock.rs:491-547` `trigger_composer_submit_with_mode` 按 Normal/ForceQueue/BypassQueueDirectSend 路由，Bypass + running 时 `DraftSubmitSource::Steer`。
- `dock.rs:567-611` `handle_secondary_enter_action`：IME、`/`、`@`、toolbar/usage popover、模板模态、危险确认、任何全局 blocking modal 打开时返回 `false`（按键仍被 composer 绑定消费，不提交/不入队）；有草稿 → 直接发送/Steer；空稿有队列 → `dispatch_all_queued_for_owner` 全发；否则 no-op。
- `dock.rs:1317-1338` `mod+enter` effect 绑定条件已加 `overlay_rev` 依赖、`pending_dangerous_permission`、`has_blocking_modal_overlay`；handler 调 `handle_secondary_enter_action`，不再提交原始 `/query` 或 `@query`。
- 新增测试 `secondary_enter_direct_sends_idle_steers_running_sends_queue_when_empty_and_blocks_during_overlays`（`tests.rs:2231-2307`）覆盖空闲直发、运行中 Steer、空稿全发队列、浮层打开拦截。
- **P2 注记**：`ForceQueue` 模式在无既有线程时直接回落直发（基线为提示「请先发送首条消息」），但当前 UI 仅在 running 主按钮调用 `trigger_composer_submit(..., true)`，而 running 必有 thread，实际路径不触发；`handle_secondary_enter_action` 对远端草稿含图片时先返回 `true` 但内部早退只发 notice，属既有边界。

---

## 二、Round 2 新发现 P1 缺陷（必须修复）

### P1-R2-1 · 既有本地线程只下发半量 `UpdateThreadConfig`，Core 无条件覆盖导致另一字段被清空

- **位置**：
  - `popovers.rs:516-575` `apply_model_selection`：本地既有线程分支 `popovers.rs:553-565` 发送 `UpdateThreadConfig { model_id: Some(model_id), thinking_level: None }`；
  - `popovers.rs:588-647` `apply_thinking_selection`：本地既有线程分支 `popovers.rs:625-637` 发送 `UpdateThreadConfig { model_id: None, thinking_level: Some(level) }`；
  - `slash.rs:414-438` 模板应用：直接将 `tpl.model.clone()` / `tpl.thinking` 透传给 `UpdateThreadConfig`，只带一个字段时另一个为 `None`。
- **Core 证据**：
  - `crates/core/src/command/dispatch.rs:664-732` `apply_thread_config_update` 最终调用 `db.update_thread_config(thread_id, model_id.as_deref(), thinking_level, now)`；
  - `crates/core/src/store/mod.rs:2068-2087` 的 SQL 为无条件覆盖：
    ```sql
    UPDATE threads SET model_id = ?1, thinking_level = ?2, updated_at_ms = ?3 WHERE id = ?4
    ```
    绑定 `model_id` 与 `thinking_level.map(ThinkingLevel::code)`，**没有 COALESCE/保留旧值逻辑**；
  - `crates/app-nsh/src/bridge/reducer.rs:920-928` 接收 `ThreadConfigUpdated` 后调用 `apply_thread_config_updated`；`crates/core/src/model/mod.rs:7360-7368` 对内存线程同样无条件赋值 `thread.model_id = model_id.clone(); thread.thinking_level = thinking_level;`。
- **实际后果**：
  - 在既有本地线程用 Model 弹层选模型 → 线程 `thinking_level` 被写为 `NULL`/内存 `None`，后续发送回落到全局默认思考档位；
  - 在既有本地线程用 Thinking 弹层选思考档位 → 线程 `model_id` 被写为 `NULL`/内存 `None`，后续发送回落到全局默认/其他模型，侧栏线程模型丢失；
  - 在既有本地线程应用只含 `model` 或只含 `thinking` 的模板 → 清空另一字段；
  - `ThreadConfigUpdated` 到达后 `mod.rs:174-181` 又会清掉 `draft_*_overrides`，因此覆盖值不能兜底被清空的数据库字段；新增单测只断言被修改字段为 `Some`，未模拟 Core 的无条件覆盖语义，故 128 测试全通过仍无法暴露该缺陷。
- **修复要求**：
  1. 对既有本地线程必须构造**完整目标配置**再派发：`model_id: Some(effective_model)` 且 `thinking_level: Some(effective_thinking)`（对照 GPUI 基线 `compose.rs:1972-1980,2010-2020` 始终同时传 `model_id` 与 `thinking_level`）。`effective_model` 取本次选择值或该线程当前 `model_id`/override/默认；`effective_thinking` 取本次选择值或线程当前 `thinking_level`/override/默认；
  2. 模板应用既有本地线程时，同样用 `tpl.model` / `tpl.thinking` 分别回填线程已有值，两个字段均为 `Some` 再下发；
  3. 远端既有线程建议同样按完整有效配置下发（虽然对端 `peer_rpc.rs:703-745` 当前会补齐缺省字段，双端一致更安全）；
  4. 补测试：断言 `UpdateThreadConfig` 同时携带 `model_id: Some(...)` 与 `thinking_level: Some(...)`（含只改模型、只改思考、模板只带一字段三种场景），并可模拟 `ThreadConfigUpdated` 后另一字段仍被保留。

### P1-R2-2 · `CoreEvent::DraftSaved` 清空 Ghost 计划与呈现回执，正常输入中 Ghost 被每次落盘回执抹掉

- **位置**：`crates/app-nsh/src/features/composer/mod.rs:218-222`：
  ```rust
  CoreEvent::DraftSaved { .. } => {
      st.invalidate_ghost_on_owner_or_draft_change();
      needs_ghost_bump = true;
      needs_local_bump = true;
  }
  ```
  `state.rs:225-233` `invalidate_ghost_on_owner_or_draft_change` 会清空 `active_ghost_plan`、`pending_ghost_frame`、`consumed_ghost_key`、`ghost_tracker.clear()` 并递增 `layout_rev`。
- **证据链**：
  - 每次草稿修改都会派发 `SaveDraft`：`crates/app-nsh/src/bridge/dispatch.rs:2062` 在 `apply_draft_mutation` 成功分支 `dispatch_core_command(ui, UiCommand::SaveDraft { payload })`；
  - Core 处理 `SaveDraft` 后对每次保存返回 `Some(CoreEvent::DraftSaved { draft_key, version, saved_len, applied })`：`crates/core/src/command/dispatch.rs:1794-1809`；
  - reducer 通知 event observers（`bridge/reducer.rs:909-919` + observer 机制），208 的 `observe_composer_core_event` 即执行上述清空。
  - 208 中 `active_ghost_plan` 只在输入/选区/IME/焦点/布局/循环键回调中重算（`refresh_ghost_plan_for_active_draft` 调用点仅 `dock.rs:401-472/951-958/976-984/1029-1034/1258-1282/1500-1528`），**没有任何 effect 监听 `ghost_rev` 或 `predictions` 去重算**；`DraftSaved` 到达后 plan 被清空且不会被重建（除非用户继续输入或再次移动光标）。
  - 结果：用户每输入一个字符 → `on_change` 算出 pending plan → 稍后 `SaveDraft` 落盘回执 `DraftSaved` 到达 → 清空 plan 与 tracker → 即使 202/216 随后呈现回执也因 `active_ghost_plan` 为空被 `route_ghost_present_receipt_to_runtimes` 拒绝；停顿输入时灰字预测消失。若连续快速输入，灰字在每次回执间闪烁/丢失。新增 `ghost_tab...` 测试未模拟 `DraftSaved` 事件，因此未捕获。
- **修复要求**：
  1. `CoreEvent::DraftSaved` 是本地草稿的持久化回执，不是外部草稿内容变更：**不得**调用 `invalidate_ghost_on_owner_or_draft_change()`；仅保留 `needs_local_bump = true`（如需刷新保存状态），不得清 `active_ghost_plan`/tracker；
  2. 若担心其他窗口/其他来源的 `DraftSaved`，按事件自带 `draft_key` / `version` 与当前活动草稿及版本比对，仅对真正不匹配当前 `active_ghost_plan` 的情况失效；
  3. 同时建议增加响应 `ghost_rev`/预测缓存变化的局部 effect 调用 `refresh_ghost_plan_for_active_draft`（一并解决 R1 P2-3：`NextPromptsReady` 到达不重算 plan），并对 `DraftSaved` 补回归：`refresh_ghost_plan` 产生 pending plan → 通知 `DraftSaved`（同 key/version）→ 断言 `active_ghost_plan` 仍存在、已确认 receipt 仍可被 `can_accept_ghost_tab` 接受。

---

## 三、Round 1 P2 闭环情况与残留 P2（不单独阻断但建议处理）

### 已闭环/明显改进
- **P2-1 StaleLocked 重绑解锁**：`state.rs:286-365` 新增 `StaleAnnotationFingerprint`，`record_stale_lock` 记录 target/range/quote 指纹；`reconcile_stale_lock_for_draft` 对同 ID 指纹变化自动解锁；测试 `stale_locked_rebind_auto_unlocks_bidirectional_menu_mutex_and_slash_chip_preserved_on_block` 覆盖同 ID 改 range/quote 自动解锁。✓
- **P2-2 呈现回执入口**：`mod.rs:113-120` + `state.rs:493-520` 已注册 `set_ghost_present_receipt_hook` 并路由到 runtime；仍严格不合成回执。✓（真实 202/216 生产者仍按审计延后，见残留注记）
- **P2-4 布局变化失效**：`bump_layout_rev` 现同步清空 plan/tracker，`on_caret_move`、`on_layout`、`handle_composer_selection_change` 之后均重算 plan。✓（但 `DraftSaved` 过度失效见 P1-R2-2）
- **P2-5 菜单焦点/阻断模态门禁与失焦关闭**：`dock.rs:1344-1410` effect 与 handler 均加 `focused`、`has_blocking_modal_overlay`、模板/危险确认门禁；`on_blur`（`dock.rs:982-996`）关闭 slash/mention 并清 trigger。✓
- **P2-6 浮层互斥与视口夹紧**：`slash.rs:316-321`、`mention.rs:194-197` 打开时关闭 `open_popover`；slash/mention/usage 列表高度统一走 `clamp_composer_popover_list_max_height`；`update_slash_trigger_from_draft` 不再无条件 `changed` 悬空变量。✓（外部点击关闭仍部分，见残留）
- **P2-7 用量诚实性**：`usage_bar.rs:874-960` `used_percent=None` 显示「剩余 —」且不绘进度条；`format_iso_reset_local_time` 解析失败返回「重置时间未知」。✓
- **P2-10 预检阻塞保留 slash chip**：`dock.rs:536-545` 不再在预检前清除 chip；`preflight.rs:73-78/127-132/426-429` 仅在 `Dispatched` 时清 chip/override；测试覆盖 `StaleLocked` 保留 chip、`Dispatched` 清除。✓（父层拒绝残留见下）
- **P2-11 Enter 非文本草稿**：`dock.rs:1019-1030` 使用 `has_submittable_active_draft`（含批注/图片/文件/引用/slash chip）。✓（引用-only 时 `build_active_send_payload` 仍不含 references，存在空转边界）
- **P2-16 生产 panic / RefCell 借用**：生产文件已无 `unwrap()/expect()/unreachable!()`（静态守卫新增检查，grep 复核通过）；Tab handler 将 `insert_text` 移出 `state` 空借用作用域后再调用（`dock.rs:1471-1535`）。✓（`stop_pending_threads` 仍为死字段，stop-pending 守卫仍未接）
- **P2-17 字号**：annotation badge、引用 chip remote tag、mention remote tag 等非代码标签已升为 `ui_font`；剩余 `code_font=13` 仅用于命令名/路径/`#seq`/`@tag` 等类代码片段，边缘可接受。

### 残留 P2（建议复审前/后续单处理）
| 编号 | 残留问题 | 位置/证据 | 建议 |
|---|---|---|---|
| P2-R2-1 | `ThreadSelected/Created/RemoteThreadOpened/Closed` observer 仅改 runtime `slash_overlay.open/mention_overlay.open = false`，未调用 `sync_store_overlay_flags`/`bump_overlay_local`，也未清 `trigger`；`store.overlays` 的 `slash_menu_open/mention_menu_open` 会保持脏 true，影响 shell EscStack/ShortcutGuard | `mod.rs:157-169`；`sync_store_overlay_flags` 仅在 `bump_overlay_local` 调用（`state.rs:395-421`） | 线程切换关闭浮层时调用 `close_slash_menu`/`close_mention_menu` 或 `sync_store_overlay_flags` + `overlay_rev` bump；补观察者后断言 `store.overlays` 为 false |
| P2-R2-2 | 光标估算启发式在重复字符中间插入/程序性改稿后 `last_observed_draft_text` 过期时会短暂偏差；依赖随后 `SelectionChange` 纠正；另 `handle_composer_selection_change` 每次选区变化都 `bump_overlay_local` 造成菜单/按键 effect 重绑与重算 | `dock.rs:365-472`；`estimate_post_edit_cursor_utf16` | 程序性 `MutateDraft` 成功后同步 `last_observed_draft_text`；仅在 open/dismissed 状态变化时 bump overlay；补重复字符/程序性清稿回归 |
| P2-R2-3 | R1 P2-3 未闭环：`NextPromptsReady` 只 bump ghost 不重算 plan；`show_tail`/`TAIL_DELAY`/`refresh_local`/`rekey` 仍无生产调用；无响应预测缓存重算 effect | `mod.rs:132-139`、`prediction.rs:26/244/279/305`；`dock.rs` 仅 5 处 effect | 增加响应 `ghost_rev`/预测信号的刷新 effect；接入尾延迟提示与本地候选（或删除无调用死代码并说明）；补 `NextPromptsReady` 后无需输入即显示灰字的测试 |
| P2-R2-4 | R1 P2-6 外部点击关闭仍不完整：toolbar popover 仅 36 DIP 右侧条（`popovers.rs:185-194`），usage 仅「关闭」按钮；`/`、`@` 无外部点击关闭；模板模态 `scroll().max_h(px(420.))` 仍未按 viewport 夹紧 | `popovers.rs:123-200`；`usage_bar.rs:702-790`；`slash.rs:1370` | 统一根级点外关闭（scrim/overlay 监听）覆盖 5+usage+slash/mention；模板模态高度也接 clamp；补外点关闭测试 |
| P2-R2-5 | R1 P2-8 仍未修：新建 Agy 会话的权限模式选择/高危确认在 `thread_id=None` 时静默 no-op，高危确认弹窗点「确认启用」后无命令无提示；父契约仍无写入新 Agy 模式偏好的 `UiCommand`/`UiPreferencePatch` | `popovers.rs:909-946`；Core `model/mod.rs:8037 set_agy_new_thread_mode_pref` 无调用方 | 向 S 报告缺失共享写入口（或经 `Custom(domain=composer)` 由父层实现）；补齐前禁用/提示新 Agy 稿模式选择；补命令捕获测试 |
| P2-R2-6 | R1 P2-9 双重复查仍在：208 `submit_with_preflight` 先调 reviewer，`Ready` 后 `SendDraft` → parent `handle_submit_draft` 又用新 request_id 调一次 reviewer；父层二次返回非 Ready 时 208 已返回 `Dispatched`，且已清 chip/override/移除队列项 | `preflight.rs:60-120`；`bridge/dispatch.rs:3045-3074`；`preflight.rs:408-430` | 与 S 约定唯一复查入口或保留 208 状态直到父层确认；若无法改父文件，Ready 分支避免先行不可逆清理（尤其队列项）并补 Ready→父层拒绝测试 |
| P2-R2-7 | R1 P2-10 残余：`submit_with_preflight` 无批注路径/Ready 分支在调用 `SendDraft` **之前**清 `confirmed_slash_by_draft` 与 `draft_*_overrides`；parent 可能因 pending create 单槽占用、远端新稿 references/images 校验失败、命令通道不可用等拒绝，草稿保留了但 chip/override 已丢 | `preflight.rs:73-78`、`preflight.rs:127-132`；`dock.rs:536-545` | 将 chip/override 清理移动到确认 `SendDraft` 被 parent 接受之后（或由父层成功结果驱动）；补父层拒绝后 chip/override 保留测试 |
| P2-R2-8 | R1 P2-12 残余：`edit_queued_item_in_composer` 仍未恢复 confirmed slash chip（内容已是展开后的命令文本）；`dispatch_queued_item_now` 失败仍 `push_front` 改变队列顺序；Awaiting 项仍 push_front 回队列并在下一次 transition 可被再次 pop/review 覆盖快照；`has_blocking_pending_interaction` 对远端仍只看 `active_remote_thread` | `queue.rs:320-336/405-475/520-553` | 编辑队列项按 payload 恢复 slash chip/目标版本；等待异步复查的项从自动出队队列移出或标记 pending；失败恢复原队列位置；远端按 `(host,thread)` 查 pending_interactions |
| P2-R2-9 | R1 P2-13 未修：mention 触发更新仍同步 `scan_workspace_files` 扫盘；slash `installed_skills.is_empty()` 在零技能时每次击键重新 `scan_installed_skills`，工作区根变化不刷新缓存 | `mention.rs:105-130`；`slash.rs:280-287` | 改后台扫描/节流缓存并记录 root 与空结果；切换工作区清缓存；补缓存/切换根测试 |
| P2-R2-10 | R1 P2-14/P2-15/P2-16 残余：`collect_mention_thread_candidates` 未排除当前活动远端线程、远端 `is_current_workspace` 恒 false；错误横幅 fallback `transient.last_submit_rejection` 在编辑后仍残留；`stop_pending_threads` 死字段且停止回执前无 stop-pending 发送拦截 | `mention.rs:62-100`；`dock.rs:1679-1690`；`state.rs:144,199`、`mod.rs:212` | 按当前远端 host/tid 排除并计算 workspace 标记；编辑时清 transient 错误或仅显示 local_notice；接入 stop-pending 守卫或删死状态 |
| P2-R2-11 | 测试覆盖仍有缺口 | `tests.rs` 新增 7 组回归但：① 模型/思考测试只断言命令字段，不模拟 Core 无条件覆盖（漏掉 P1-R2-1）；② 无 `DraftSaved` 事件回归（漏掉 P1-R2-2）；③ 迟到队列回执不清新稿仍只断言 `QUEUED_SUBMIT_ORIGIN_PREFIX`，未真实模拟回执后新草稿保留；④ 无 popover 外点关闭/焦点门禁渲染集成测试；⑤ 无 Agy 新稿权限确认命令测试；⑥ 光标估算仅测末尾输入，未测重复字符中间插入/程序性改稿 | 建议先补 ①、② 与 P1-R2-1/R2-2 对应的失败→通过回归，再补其余 |
| P2-R2-12 | `route_ghost_present_receipt_to_runtimes` 依赖 thread-local `COMPOSER_RUNTIMES`，若 202/216 从非 UI 线程调用 `ghost_presented_receipt` 将找不到 runtime；且 `set_ghost_present_receipt_hook` 为单槽，若 216 也注册会覆盖 208 | `state.rs:424-520`；`contracts/viewport.rs:317-360` | 明确约定回执必须在 UI 线程派发并在注释/契约注明，或改为线程安全队列投递；与 216 约定单槽归属或改为多监听者 |

---

## 四、红线与范围复核（Round 2）

- **范围**：仅 `crates/app-nsh/src/features/composer/**` 12 文件；`git diff --name-status` 与 S 提供一致；0 冻结父文件改动。✓
- **禁止改动**：审查过程未改任何业务源码（仅写本报告于 `.workorders/208/REVIEW_R2.md`）。✓
- **15px 字号**：生产文件剩余 `code_font` 仅用于命令名/路径/序号等代码性文本，未见新增 `<15px` 正文字面量；静态守卫新增 `unreachable!()`/`.unwrap()`/`.expect(` 检查，复核生产文件均已清零。✓
- **活动指针代替 target**：未发现活动指针读取。✓
- **原始 token 行订阅**：仍仅有 lifecycle `EventObserver` 与 DomainSignals/selector 订阅，无 RowSlot/StreamDelta 订阅。✓
- **单次挂载**：`shell/layout.rs:289` 单次 `mount`；`<Input>` 仍稳定在 dynamic 外构造，`ghost_overlay`/overlays/top-shelf/toolbar/usage 各自局部 dynamic；`on_change`/`on_selection_change` 改为独立 helper 函数但挂载结构未变。✓
- **构建/测试声明**：S 报告 `rustfmt --check exit=0`、`cargo check` 0 warning、`cargo test` 3/3 128 passed；本轮未执行 cargo/rustc，采信 S 串行事实，但测试未覆盖 P1-R2-1 的 Core SQL 覆盖语义与 P1-R2-2 的 `DraftSaved` 事件路径。

## 五、结论与最小返修清单

**裁决：`request_changes`（新 HEAD `0dc79a6f5b9fa1c27153d38cf4f1c35e3de4c5ea`）**

必须完成：
1. 修复 **P1-R2-1**：本地既有线程的 `UpdateThreadConfig`（模型弹层、思考弹层、既有线程模板应用）统一回填另一字段为 `Some(current_value)`，确保 Core SQL/`ThreadConfigUpdated` 不清空 `thinking_level`/`model_id`；补「只改模型保留思考 / 只改思考保留模型 / 模板单字段保留另一字段」的失败→通过回归测试（断言命令双字段均 `Some`，或直接验证模型状态在 `ThreadConfigUpdated` 后保留）。
2. 修复 **P1-R2-2**：移除 `CoreEvent::DraftSaved` 对 `invalidate_ghost_on_owner_or_draft_change()` 的调用（或按当前 `draft_key`/`version` 精确判定外部漂移），保证每次落盘回执不会清空 `active_ghost_plan`/`ghost_tracker`；同时补响应 `ghost_rev`/预测缓存的局部刷新 effect，并增加 `DraftSaved` 后 plan/receipt 仍有效的回归测试。
3. 复审时一并确认 P2-R2-1（`store.overlays` 同步关闭）、P2-R2-6/P2-R2-7（二次复查与父层拒绝前不可逆清理）、P2-R2-11（补齐 P1-R2-1/P1-R2-2 及迟到回执测试）是否处理；其余 P2 可在复审说明中约定后续单跟进。

**上述两项修复并补齐回归测试、S 重新串行验证通过后可批准合入。**
