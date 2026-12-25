Verdict: approve_with_notes | P0: 0 / P1: 0 / P2: 11

REVIEW 208 008db4d7d7139db41f538ea0c2065b54fbae50b9 approve_with_notes

# 工单 208（Wave 2A `features/composer/**`）Round 3 轻量增量复审报告

- 工单：`208`
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__208-feature-composer`
- 分支：`wo/208-feature-composer`
- 被审精确 HEAD：`008db4d7d7139db41f538ea0c2065b54fbae50b9`
- 前序被审 HEAD：`0dc79a6f5b9fa1c27153d38cf4f1c35e3de4c5ea`
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查人：`R-208`（Round 3 只读增量复审；未运行任何 `cargo` / `rustc`，未修改任何业务源码）
- 范围核验：`git diff --name-status <base>..HEAD` 严格为 `crates/app-nsh/src/features/composer/**` 12 文件，0 触碰 42 份冻结父文件；R3 增量 `0dc79a6f..008db4d7` 仅改动 6 个 composer 文件（`dock.rs`、`mod.rs`、`popovers.rs`、`slash.rs`、`state.rs`、`tests.rs`），`git status --short` 干净。S 报告 `rustfmt --edition 2024 --check exit=0`、`cargo check` 0 告警、`cargo test` 3/3 130 passed（+2 条 R3 回归单测）仅采信为环境事实，本轮未重复执行编译。

## 最终裁决

**`approve_with_notes`（P0: 0 / P1: 0 / P2: 11）**

Round 2 的两项 P1 回归及重点 P2 均已在 `008db4d7` 准确闭环；本轮增量未发现新的 P0/P1 缺陷，仅余非阻塞 P2 建议，可批准放行。

---

## 一、重点核查点逐项结论

### 1. `P1-R2-1` 完整回填 `UpdateThreadConfig` / `UpdateRemoteThreadConfig` 双字段 —— **通过（闭环）**

- **`resolve_effective_thread_config`（`popovers.rs:516-550`）**：
  - 先按 `draft_key` 取 `draft_model_overrides` / `draft_thinking_overrides`；
  - `effective_model` 依次回退：override → `active_display_thread().model_id`（非空）→ `active_selected_model()`；
  - `effective_thinking` 依次回退：override → `active_display_thread().thinking_level` → `active_thinking_level()`；
  - 返回值 `(Option<String>, ThinkingLevel)`，供模型/思考/模板三条路径统一回填。
- **切模型（`apply_model_selection`，`popovers.rs:556-614`）**：在写 override 之前调用 `resolve_effective_thread_config` 取 `effective_thinking`；远端/本地既有线程分别发送 `UpdateRemoteThreadConfig { model_id: Some(model_id), thinking_level: Some(effective_thinking) }` 与 `UpdateThreadConfig { model_id: Some(model_id), thinking_level: Some(effective_thinking) }`，不再传 `None`。
- **切思考档位（`apply_thinking_selection`，`popovers.rs:621-680`）**：取 `effective_model`，远端/本地既有线程均发送 `model_id: effective_model, thinking_level: Some(level)`。
- **单字段模板应用（`slash.rs:410-445`）**：先 `resolve_effective_thread_config` 得 `(current_model, current_thinking)`；`effective_model = tpl.model.clone().or(current_model)`，`effective_thinking = Some(tpl.thinking.unwrap_or(current_thinking))`；本地/远端既有线程均回填完整两字段；overrides 仍只写入模板显式指定的字段（未指定字段由线程配置保持，行为正确）。
- **与真实 Core SQL 语义一致性**：已核对 `crates/core/src/store/mod.rs:2068-2087`（`UPDATE threads SET model_id = ?1, thinking_level = ?2, ...` 无条件覆盖）与 `crates/core/src/model/mod.rs:7360-7368`（`thread.model_id/thinking_level` 无条件赋值）——现在三条本地路径均保证 `model_id`/`thinking_level` 非 `None` 回填（除非线程原本两者皆无），不会再清空未修改列。
- **测试**：新增 `update_thread_config_preserves_unmodified_field_for_model_thinking_and_single_field_templates`（`tests.rs:2391-2568`）覆盖 ① 只改模型保留 `High`、② 只改思考保留 `o3`、③ `modelonly` 模板保留 `XHigh`、④ `thinkonly` 模板保留 `gpt-5.4-codex`，并在模拟 `apply_thread_config_updated` + `CoreEvent::ThreadConfigUpdated` 后断言两字段均保留。

### 2. `P1-R2-2` `DraftSaved` 灰字/回执精确保护 —— **通过（闭环）**

- **`mod.rs:224-249` `CoreEvent::DraftSaved { draft_key, version, applied, .. }`**：
  - 取当前活动草稿 key（`active_composer_draft_key().unwrap_or_default()`）；
  - 仅当 `applied == true` 且 `draft_key == active_key` 且存在 `active_ghost_plan` 满足 `plan.key.owner == *draft_key && *version > plan.key.draft_rev` 时，才调用 `invalidate_ghost_on_owner_or_draft_change()` 并 `needs_ghost_bump = true`；
  - 同版本落盘回执（`version == plan.draft_rev`，每次击键 SaveDraft 的正常 ack）、迟到旧版本（`version < plan.draft_rev`）、`applied == false`、其他草稿 key 的回执均**不会**清空 `active_ghost_plan`/`ghost_tracker`。
- **语义核对**：`apply_draft_mutation` 每次编辑派发 `SaveDraft`（`bridge/dispatch.rs:2062`），Core 在 `crates/core/src/command/dispatch.rs:1794-1809` 对每次 SaveDraft 返回同版本 `DraftSaved`；该版本等于当前 `plan.key.draft_rev`，因此正常编辑的回执全部被保护；若确有外部 applied 保存严格推进版本（`version > plan.draft_rev`），仍会正确失效陈旧灰字。
- **测试**：新增 `draft_saved_preserves_presented_ghost_next_prompts_refreshes_plan_and_thread_switch_clears_store_overlays`（`tests.rs:2571-2790`）覆盖同版本 ack 保留 plan + presented receipt、旧版本 ack 保留、更高版本 ack 失效并拒绝 Tab。

### 3. `P2-R2-3` `NextPromptsReady` / `PredictionTailPending` 无需额外击键重算灰字 —— **通过（闭环，尾延迟 UI 仍未接，见 P2）**

- `state.rs:377-425` `MountedComposerSignals` 新增 `prediction_rev` 与 `ComposerRuntime::bump_prediction()`。
- `dock.rs:731/736-740/775-788`：`mount` 新建 `prediction_rev` signal 并注册局部 `effect`：读取 `prediction_rev.get()`，`rev == 0` 时提前返回（避免初始化空刷新），之后每次递增调用 `refresh_ghost_plan_for_active_draft(&store_pred, &rt_pred, 0)`。
- `mod.rs:143-156/258-266`：`NextPromptsReady` 与 `PredictionTailPending` 更新预测缓存后置 `needs_prediction_refresh = true`；在释放 runtime state 借用后，已挂载 UI 走 `runtime.bump_prediction()` 触发上述 effect（effect 内 refresh 会 `bump_ghost`）；无挂载 headless 路径直接调用 `refresh_ghost_plan_for_active_draft`。两条路径均不依赖额外击键。
- **测试**：R3 测试已模拟 `ThreadSelected` 初始化 round → 设置 `prompt_prediction_enabled`/焦点/选区/caret/clip → 注入 `NextPromptsReady` → 断言 `active_ghost_plan.is_some()`（无需输入/选区事件）。注：测试运行在无 `mount` 的 headless 分支，挂载态 `prediction_rev` effect 路径未直接单测（见 P2-R3-2，但代码路径简单且信号/effect 语义与既有 `ghost_rev`/`stopwatch_tick` 一致）。

### 4. `P2-R2-1` 会话切换同步清空浮层触发并同步 `store.overlays` —— **通过（闭环）**

- `mod.rs:157-175`：`ThreadSelected | ThreadCreated | RemoteThreadOpened | RemoteThreadClosed` 分支现在同时执行：
  - `invalidate_ghost_on_owner_or_draft_change()`；
  - `slash_overlay.open = false; slash_overlay.trigger = None; mention_overlay.open = false; mention_overlay.trigger = None;`；
  - `needs_ghost_bump = true; needs_overlay_bump = true; needs_local_bump = true;`。
- `mod.rs:267-269`：state 借用释放后，若 `needs_overlay_bump` 调用 `runtime.bump_overlay_local(ui)`——其内部 `sync_store_overlay_flags(store, &state)` 会同步 `overlays.slash_menu_open/mention_menu_open/composer_menu_open/slash_template_modal_open/dangerous_confirm_open/composer_focused/is_composing` 并 bump `overlay_rev`。
- **测试**：R3 新增测试在 `update_slash_trigger_from_draft` 打开浮层（断言 `store.overlays.slash_menu_open == true`）后通知 `ThreadSelected`，断言 runtime 两个 overlay 均关闭且 `store.overlays.slash_menu_open/mention_menu_open == false`。

### 5. 无新引入 P0/P1 复核

- 逐行审阅 R3 全部生产代码改动（`popovers.rs`/`slash.rs`/`state.rs`/`mod.rs`/`dock.rs`）：
  - `resolve_effective_thread_config` 内部先取 `runtime.state` 临时借用（块结束即释放）后再取 `model.borrow()`，无交叉重入；返回值只读，不写模型。
  - `apply_model_selection` / `apply_thinking_selection` 的 `resolve_effective_thread_config` 均在写入 override 之前调用，保证回填的是「本次改动之前」的目标配置；`accept_slash_item` 在模板字段应用前调用，且仅在 `tpl.model/thinking` 至少一个为 `Some` 时执行，逻辑正确。
  - `DraftSaved` 分支的失效条件严格限于 `applied && 同 active key && version > plan.draft_rev`，不会误杀本地同版本/迟到旧版本回执。
  - `prediction_rev` 初始 `rev == 0` 短路，避免 mount 时无谓清空；`needs_prediction_refresh` 的处理位于 runtime state 块释放之后，`bump_prediction` 与 effect 内 `refresh_ghost_plan_for_active_draft` 的 state 借用不重叠。
  - `needs_overlay_bump` 的 `bump_overlay_local` 在 state 块释放后调用，内部 `sync_store_overlay_flags` 使用短临时借用，与 R1 修复后的 `bump_local` 重入规则一致。
- 范围/红线：无新增 `<15px` 正文字面量、无生产 `unwrap()/expect()/unreachable!()`、无活动指针读取、无原始 token 订阅、未触碰冻结父文件。

---

## 二、Round 3 剩余 P2 建议（非阻塞，均不阻断合入）

| 编号 | 说明 | 位置/证据 | 建议 |
|---|---|---|---|
| P2-R3-1 | `DraftSaved` 观察者持有 `runtime.state.borrow_mut()` 期间再 `ui.model.borrow()`；而 `snapshot_active_composer_target` 等路径是持 `ui.model` 借用期间再短暂借 `runtime.state`，嵌套借用顺序相反。当前单线程同步路径无重入触发，但属潜在借用顺序隐患 | `mod.rs:232-244`；对照 `dock.rs:197-219` | 在进入 runtime state 可变借用前先读取 `active_key`（或放开 state 借用后再读），避免嵌套不同 RefCell 的相反顺序 |
| P2-R3-2 | R3 测试走 headless 分支（无 `mount`，`mounted_signals == None`），`prediction_rev` 挂载态 effect 路径未被测试直接覆盖；R2 遗留的尾延迟提示与本地历史候选仍为死代码（`show_tail`/`TAIL_DELAY`/`refresh_local`/`rekey` 无生产调用） | `dock.rs:775-788`；`mod.rs:258-266`；`prediction.rs:26/244/279/305` | 若后续可挂载真实 NSH 根测试，补 `NextPromptsReady` 后经 effect 触发 plan 的用例；接入 `show_tail` 尾延迟 UI 与 `refresh_local` 本地候选，或删除无用代码/注明延后 |
| P2-R3-3 | 远端既有线程在 `summary.thinking_level` 为 `None` 但服务端 meta 有值时，`resolve_effective_thread_config` 会回填本地 `active_thinking_level()` 的 `High` 并显式 `Some(High)` 下发 `UpdateRemoteThreadConfig`，可能覆盖服务端未知/既有值（本地线程无此问题；远端 summary 正常携带值时行为正确） | `popovers.rs:516-550,577-584`；对端 `peer_rpc.rs:703-745` | 远端路径若本地 summary 明确 `thinking_level == None`，可考虑保留 `None`（让服务端按 `or(meta.thinking_level)` 保留），或确认远端打开快照 summary 始终携带权威 thinking；补 remote thinking=None 保留用例 |
| P2-R3-4 | R1/R2 P2 外部点击关闭仍不完整：toolbar popover 仅 36 DIP 右侧条可点关闭，usage 弹层仅「关闭」按钮；`/`、`@` 浮层无外点关闭；模板模态 `scroll().max_h(px(420.))` 仍未按 viewport 夹紧 | `popovers.rs:123-200`；`usage_bar.rs:702-790`；`slash.rs:1370` | 统一根级外点关闭/遮罩覆盖 5+usage+slash/mention；模板模态高度也走 `clamp_composer_popover_list_max_height`；补渲染/交互测试 |
| P2-R3-5 | R1 P2 Agy 新稿权限 no-op 仍未处理：新建 Agy 会话选权限模式或高危确认后 `thread_id=None` 分支无命令/无提示；父契约仍无写入 `agy_new_thread_mode_pref` 的共享入口 | `popovers.rs:909-946`；Core `model/mod.rs:8037` 无调用方 | 向 S 报告缺失写入口（或经 `Custom(domain="composer")` 由父层实现）；补齐前禁用/提示新 Agy 稿模式选择，避免弹「确认启用」后静默丢弃 |
| P2-R3-6 | 双重发前复查与父层拒绝状态残留：208 `submit_with_preflight` Ready 后 `SendDraft` → parent `handle_submit_draft` 再次调用 reviewer；若父层二次返回非 Ready 或 `build_submit_command`/pending create 校验失败，208 已返回 `Dispatched`，且已在 preflight 内清 chip/override、在队列 revalidate 中移除队列项 | `preflight.rs:73-78/127-132/408-430`；`bridge/dispatch.rs:3045-3074` | 与 S 约定唯一复查入口，或保留可恢复状态直到父层确认；补「208 Ready → 父层拒绝」回归，断言 chip/override/队列项可恢复 |
| P2-R3-7 | 队列编辑/手动发送保真度：`edit_queued_item_in_composer` 未恢复 confirmed slash chip；`dispatch_queued_item_now` 失败 `push_front` 改变 FIFO 顺序；Awaiting 项仍留在队列，下一次 transition 可再次 pop/review 覆盖 pending 快照；`has_blocking_pending_interaction` 远端仅看 `active_remote_thread` | `queue.rs:320-336/405-475/520-553` | 编辑时按 payload 恢复 slash chip/目标版本；等待异步复查项移出自动出队队列或标记 pending；失败恢复原位置；远端按 `(host, thread)` 查 pending_interactions |
| P2-R3-8 | 同步扫描性能：mention 触发更新仍同步 `scan_workspace_files`；slash 在零技能场景每次击键重新 `scan_installed_skills`，缓存不随工作区切换失效 | `mention.rs:105-130`；`slash.rs:280-287` | 改后台扫描/节流缓存并记录扫描 root（含空结果）；切换工作区清空缓存 |
| P2-R3-9 | 若干 UI/交互残留：mention 候选未排除当前活动远端线程且远端 `is_current_workspace` 恒 false；编辑草稿后 `transient.last_submit_rejection` 旧错误横幅仍通过 fallback 显示；`stop_pending_threads` 仍为死字段且停止回执前无 stop-pending 发送拦截 | `mention.rs:62-100`；`dock.rs:1679-1690`；`state.rs:144/199`、`mod.rs:212` | 按当前远端 host/tid 排除并计算 workspace 标记；编辑时清 transient 错误或仅显示 local_notice；接入 stop-pending 守卫或移除死状态 |
| P2-R3-10 | 光标估算启发式残留：`estimate_post_edit_cursor_utf16` 对重复字符中间插入存在多解（当前依赖随后 `SelectionChange` 纠正）；`last_observed_draft_text` 不随发送清稿/slash 剥离等程序性 `MutateDraft` 更新；`handle_composer_selection_change` 每次选区变化均 `bump_layout_rev` + 重算触发（overlay_local bump 频率偏高） | `dock.rs:365-472` | 程序性草稿变更后同步 `last_observed_draft_text`；仅在状态实际变化时 bump overlay；补重复字符中间插入/程序性清稿回归 |
| P2-R3-11 | 测试覆盖与跨模块约定残留：迟到队列回执不清新草稿仍仅断言 `QUEUED_SUBMIT_ORIGIN_PREFIX`，未真正模拟回执后新草稿保留；无 popover 外点关闭/模态焦点门禁渲染集成测试；无 Agy 新稿权限确认命令测试；`route_ghost_present_receipt_to_runtimes` 依赖 thread-local 运行表，若 202/216 从非 UI 线程回调将找不到 runtime，且 `set_ghost_present_receipt_hook` 单槽若被其他模块再注册会覆盖 208 | `tests.rs`；`state.rs:493-520`；`contracts/viewport.rs:317-360` | 补迟到回执真实模拟、外点关闭/焦点门禁、Agy 新稿权限测试；与 202/216 明确回执在 UI 线程派发并约定单槽/多监听归属 |

---

## 三、Round 2 重点项状态汇总

| Round 2 项 | Round 3 状态 |
|---|---|
| P1-R2-1 半量 `UpdateThreadConfig` 清空另一字段 | **已修复**：`resolve_effective_thread_config` 回填双字段，三路径 + 新增单测验证 |
| P1-R2-2 `DraftSaved` 清空 Ghost 计划/回执 | **已修复**：仅 `applied && 同 active key && version > plan.draft_rev` 失效，同版本/旧版本保留；新增测试覆盖 |
| P2-R2-3 `NextPromptsReady` 无击键重算灰字 | **已修复（核心）**：`prediction_rev` + 局部 effect + headless 直调双路径；尾延迟 UI 仍为 P2-R3-2 |
| P2-R2-1 会话切换同步关浮层与 `store.overlays` | **已修复**：清 trigger/open + `needs_overlay_bump` → `bump_overlay_local`，新增测试覆盖 |
| R1 P1-1 / P1-3 / P1-5 | 保持闭环，无回退 |
| 其余 R1/R2 P2 | 部分顺带改进（panic 清零、借用移出、honesty、viewport clamp 等），其余汇总于上表 P2-R3-1~11，均为非阻塞 |

## 四、结论

- **P0: 0 / P1: 0 / P2: 11（非阻塞建议）**
- **Verdict: `approve_with_notes`**，批准 HEAD `008db4d7d7139db41f538ea0c2065b54fbae50b9` 合入；上表 P2 建议由 S/后续维护单按优先级跟进即可（其中 P2-R3-1 借用顺序、P2-R3-3 远端 thinking 回填、P2-R3-6 父层拒绝前状态可恢复性建议在后续窗口优先顺手处理）。
