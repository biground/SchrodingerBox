REVIEW 208 b7e6513724d6f3b650c116eeae6452ef720e5f8b request_changes

# 工单 208（Wave 2A `features/composer/**`）Round 1 独立对抗审查报告

- 工单：`208`
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__208-feature-composer`
- 分支：`wo/208-feature-composer`
- 被审精确 HEAD：`b7e6513724d6f3b650c116eeae6452ef720e5f8b`
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查人：`R-208`（只读审查；未运行任何 `cargo` / `rustc`，未修改任何业务源码）
- 已核对 S 串行事实：`git diff --name-status <base>..<HEAD>` 严格为 `crates/app-nsh/src/features/composer/**` 下 12 个文件（`mod.rs` 修改 + 11 个新增），0 触碰 42 份冻结父文件；`git status --short` 干净。S 报告的 `rustfmt --check exit=0`、`cargo check` 0 warning、3/3 `cargo test` 122 passed 仅作为待复核环境事实采信，本轮未重复执行编译。

## 最终裁决

**`request_changes`**

存在 5 组 P1 实质功能/契约缺陷（输入事件时序导致 `/` 与 `@` 浮层触发失效或滞后；模型/思考/模板覆盖跨线程泄漏且远端配置未生效；异步发前复查期间被用户删除/编辑的队列项仍会发送；生产代码恒真 `owner_matches` 导致 Ghost 缺少 owner/draft 隔离；`Ctrl/Cmd+Enter` 语义倒置且未在斜杠/引用浮层打开时拦截），另有多组 P2 完整性与覆盖缺口。修复 P1 并补齐对应回归测试后可复审。

---

## 一、P1 实质缺陷（必须修复）

### P1-1 · `/` 与 `@` 浮层触发读取陈旧选区，首个触发字符不开浮层且过滤永远滞后一字符

- **位置**：`crates/app-nsh/src/features/composer/dock.rs:708-737`（`on_change`），`dock.rs:738-746`（`on_selection_change`），`slash.rs:239-250`、`mention.rs:133-145`。
- **证据**：
  - `on_change` 在派发 `MutateDraft::SetText` 后，从 `rt_change.state.borrow().selection.end` 读取光标并传给 `update_slash_trigger_from_draft` / `update_mention_trigger_from_draft`；而 `st.selection` 仅由稍后到达的 `on_selection_change` 更新。
  - NSH 三个平台文本输入均先发 `ChangeText` 再发 `SelectionChange`：Windows `nsh-platform-windows/src/text_input.rs:3640-3647`（`report_text` 在 `report_selection` 之前）、Linux `nsh-platform-linux/src/text_input.rs:426-432`、macOS `nsh-platform-macos/src/text_input.rs:594-610`。因此 `on_change` 运行时 `st.selection` 仍是编辑前光标。
  - `on_selection_change` 只更新 `st.selection`、bump layout、刷新 ghost，**没有**重新计算 `/` 或 `@` 触发。
  - 结果推演：空输入输入 `/` 时旧光标 `0`，`detect_slash_trigger("/", 0)` 返回 `None` → 浮层不打开；随后选区变 `1` 仍不打开。再输入 `r` 时 `on_change` 用旧光标 `1` 检测 `"/r"` → 以 query `""` 打开浮层（丢掉 `r`）；后续每个字符都滞后一字符（`/re` 时 query 为 `"r"`）。`@` 完全同构。仅输入单个 `/` 或 `@` 后停手，浮层根本不出现；方向键/点击移动光标也不会更新或关闭已打开的触发浮层。
  - 该缺陷与 DISPATCH 必达项「输入 `/` 触发可滚动浮层」「输入 `@` 触发补全浮层」及「IME 组合输入直通」直接冲突；静态编译与现有纯函数测试均无法发现。
- **修复要求**：
  1. 不再在 `on_change` 里用陈旧 `st.selection` 作为新光标；使用编辑后文本推导（如末尾编辑时取新 UTF-16 长度，或等待同批 `SelectionChange`），或在 `on_selection_change` 中同步按 `(draft, sel.end)` 重算并刷新 `/` 与 `@` 触发/投影；
  2. 浮动菜单打开期间光标移动（选区变化）必须重算/关闭触发；IME 组合期间继续短路关闭；
  3. 增加按真实事件顺序（先 ChangeText 后 SelectionChange）的回归用例，断言输入单个 `/`、`@` 即打开浮层，`/review` 查询逐字符正确。

### P1-2 · 模型/思考/模板覆盖存于全局 runtime 且永不清理，跨线程泄漏并向既有会话发送错误配置；远端与既有线程配置未下发

- **位置**：`dock.rs:197-214`（`snapshot_active_composer_target` 优先取 runtime override），`popovers.rs:515-608`（Model）、`popovers.rs:620-665`（Thinking），`slash.rs:395-415`（LocalTemplate），`state.rs:137-138`；对照基线 `crates/app/src/layout/compose.rs:1972-2040,5174-5205`。
- **证据**：
  - `template_override_model` / `template_override_thinking` 在 Model/Thinking 弹层与模板选择时写入，整个 `composer/**` 中**没有任何清理路径**（搜索仅见写入与读取）。
  - `snapshot_active_composer_target` 中 `model_id = override_model.or_else(...)` 无条件压过 `active_selected_model()` 与 `active_display_thread().model_id`；`thinking_level` 同样取 override 优先。`build_active_send_payload` 把该 `model_id` / `thinking_level` 写入每个 `SendDraftPayload`；本地既有线程 `UiCommand::SubmitPrompt` 携带 `model_id`，Core `crates/core/src/command/dispatch.rs:486-490`（另见 `codex.rs:206,222`、`agy.rs:1568`）使用 `model_id.or_else(|| thread.model_id)`，即 payload 显式模型会实际改写/驱动该线程所用模型。
  - 场景：在新会话应用带 `model/thinking` 的模板，或在 Model 弹层选中一次模型，随后切到任意本地既有线程/其他 harness（甚至 Agy 线程）或新会话：工具栏标签与发送载荷继续使用旧覆盖，用户未再选择却被强制用另一模型/思考档位；远端线程选中模型/思考时只发 `UiPreferencePatch::ManualDefaultModel/DefaultThinkingLevel`（全局默认）并设置本地 override，**未**调用 `UpdateRemoteThreadConfig` / `UpdateThreadConfig`，而 `SendRemoteThreadPrompt` 载荷根本没有 `model_id`/`thinking_level`，远端线程实际配置不变但 UI 显示为已选。
  - 对照 GPUI 基线：模型/思考选择对 remote thread 发 `UpdateRemoteThreadConfig`、对 local thread 发 `UpdateThreadConfig`、对新会话稿写会话级 draft/default，模板通过 `store.apply_slash_template` 应用到目标会话/新稿而非全局悬挂。
- **修复要求**：
  1. 覆盖值必须绑定到具体草稿/线程目标（按 `draft_key` 或明确会话作用域），在切会话、切换草稿 owner、提交成功后按语义清理或回落到目标线程配置；
  2. 对本地既有线程发出 `UpdateThreadConfig { thread_id, model_id, thinking_level }`（基线一致）；对远端既有线程发出 `UpdateRemoteThreadConfig`；模板应用既有线程时同样下发；若冻结父契约缺少远端新稿 model/thinking 的写入口，应停手回报 S 补齐共享能力，不能静默假装生效；
  3. 补跨线程隔离测试：选择模型/应用模板 → 切另一线程/远端目标 → 断言工具栏显示与 `SendDraftPayload` 均回到目标自身配置且不回放旧 override。

### P1-3 · 异步发前复查期间，用户删除或编辑队列项后，旧快照仍被发送

- **位置**：`preflight.rs:298-408`（`handle_preflight_revalidate_notice`），`preflight.rs:282-292` 注释声称「For queued submits: verifies the queued item has not been edited or removed」（实际无此代码）；`queue.rs:430-452`（非 `Dispatched` 将 item `push_front` 回队列）与 `queue.rs:312-380`（编辑移除 item）；`dock.rs:1489-1556`（队列抽屉删除按钮直接 `remove_item`）。
- **证据**：
  - 自动出队（`process_pending_thread_transitions`）或手动 `dispatch_queued_item_now` 出队时，若 `submit_with_preflight` 返回 `AwaitingLoading` / `AwaitingPage`，代码把该 `QueuedDraftItem` 重新 `push_front` 回队列，同时建立 `PendingSubmitSnapshot { source_queue_id: Some(qid), payload, ... }`。
  - 此快照对用户仍可见且可操作：点击队列行「×」会 `remove_item` 删除该队列项；点击「编辑」会 `remove_item` 并把旧内容回填草稿后由用户改写。
  - `handle_preflight_revalidate_notice` 仅在 `snapshot.source_queue_id.is_none()`（直接发送）时核对 owner / draft_version / annotations 漂移；队列来源快照完全跳过任何「队列项仍存在且内容未变」检查。随后 `PreflightReviewOutcome::Ready` 分支执行 `st.queue.remove_item(owner_key, qid)`（此时已空操作）并直接 `handle_intent(ui, UiIntent::SendDraft(snapshot.payload))`。
  - 结果：用户明确删除的排队消息在 `210/211` 完成通知后仍被发出；用户编辑后的旧快照也会被发出，而编辑内容留在草稿中，造成「删了还发 / 改后发旧稿」，直接违反 DISPATCH「已编辑/已切走/失败均不发」「仅在出队时真正提交」与 `Prep-B`。
- **修复要求**：
  1. 队列快照保留不可变 payload 与 `queue_id`；在派发新快照前（或等待异步复查期间）将对应队列项移出可编辑抽屉/标记为 pending，避免双态并存；若选择保留队列项，则每次通知 Ready 前必须校验队列项仍存在且 `payload == snapshot.payload`，一旦被删除/编辑/移出即清除 `pending_preflight_submit` 并拒绝发送；
  2. 修复 `preflight.rs` 注释与实现不一致；
  3. 增加回归测试：`Loading`/`NeedPage` → 删除队列项 → `notify_preflight_revalidate(Ready)` 断言零 `SubmitPrompt`；编辑队列项（版本/payload 变化）→ `Ready` 同样零发送。

### P1-4 · Ghost 预测生产门禁 `owner_matches` 恒为 `true`，`can_accept_ghost_tab` 不比对 `plan.key.owner` 与 `draft_rev`，存在陈旧/跨线程灰字采纳风险

- **位置**：`dock.rs:404-412`（`refresh_ghost_plan_for_active_draft` gate 构造），`dock.rs:1160-1176`（can_tab 判定 gate），`dock.rs:1208-1220`（Tab handler gate），`prediction.rs:830-855`（`can_accept_ghost_tab`），`mod.rs:116-200`（CoreEvent observer 未在 `ThreadSelected`/`ThreadCreated`/`RemoteThreadOpened`/`DraftSaved` 等清理或重算 ghost plan），`dock.rs:817-840`（ghost overlay `dynamic` 只读 `ghost_rev`/`theme_mode`）。
- **证据**：
  - `PredictionInput.owner_matches` 是公开安全门，但生产代码两处均硬编码 `owner_matches: true`；`can_accept_ghost_tab` 只检查 `plan.readable`、`consumed_key`、选区是否在**当前** draft UTF-16 末端、suffix 可插入性、`tracker.is_presented_for(&plan.key, window, min_frame)` 与 `input_gate.can_accept`；**从未**将 `plan.key.owner` 与当前活动 `draft_key` 比较，也**从未**将 `plan.key.draft_rev` 与当前 draft 版本比较（`draft_rev` 在 `GhostPresentKey` 中定义了却没有任何生产校验）。
  - `active_ghost_plan` 只在输入 `on_change` / `on_selection_change` / `on_composition_change` / `on_focus` / 循环快捷键里重算；Core 事件 `ThreadSelected`、`ThreadCreated` 等不会清空或刷新 `active_ghost_plan`（`observe_composer_core_event` 未处理，`ThreadSelected` 甚至不触发任何 bump）。NSH 受控输入在程序性切换文本时，若选区数值不变（如两线程草稿长度/光标同位）不会发 `SelectionChange`（平台注释：`if input.selection.replace(range) != range` 才发），也不会发 `ChangeText`。
  - 场景：线程 A 草稿已展示并（在 202/216 接入回执后）确认呈现灰字 `" world"`；用户通过键盘会话标签/程序性选择切到线程 B（输入未失焦），B 草稿长度/光标恰好在末端且与新 plan 校验长度兼容；`active_ghost_plan` 仍是 A 的 plan/key，`owner_matches` 恒真，tracker 仍持有 A 的已呈现回执，Tab 会把 A 的后缀插入 B 草稿。即便未呈现，旧线程灰字也会继续绘制在新线程输入框上（overlay 不随 `active_thread` 更新）。
  - 违反 DISPATCH「owner 隔离」「核对 owner、版本、候选轮次、选区、窗口…」「切会话/失焦失效」及 `AUDIT_REPORT_R2 §四` 对 `208` 的灰字门禁要求。
- **修复要求**：
  1. 门禁必须真实比较 `plan.key.owner == active_composer_draft_key().unwrap_or_default()`、`plan.key.draft_rev == active draft version`、`plan.key.selection_utf16 == current selection.end`，并把 owner/draft_version 直接作为 `can_accept_ghost_tab` 的必需参数而非信任调用方；
  2. `active_ghost_plan` 随活动目标/草稿 owner 变化立即失效（`ThreadSelected`/`ThreadCreated`/`RemoteThreadOpened`/远端切换/草稿外部变更事件清理并 bump ghost），ghost overlay 至少响应 `active_thread`/`composer_rev`；
  3. 增加回归：线程 A 已呈现 plan → 切线程 B（不发选区事件）→ `can_accept_ghost_tab` 必须 false；同线程 draft 版本漂移亦 false。

### P1-5 · `Ctrl/Cmd+Enter` 无条件强制排队（空闲线程把消息卡进队列、运行中不 Steer），且 `/`、`@` 浮层打开时未拦截会提交原始触发文本

- **位置**：`dock.rs:1063-1084`（`mod+enter` 绑定与激活条件），`dock.rs:345-365`（`trigger_composer_submit`：`should_queue = (force_queue || target.is_running) && thread_id...`）；基线对照 `crates/app/src/layout/compose.rs:2451-2485`（`submit_or_steer_all_queued`：`DirectSendDraft` / `SendAllQueued`）、`crates/app/src/layout/mod.rs:1911-1917`、`crates/app/src/layout/compose.rs:4357-4420`（`/`、`@` 菜单打开时 `Ctrl/Cmd+Enter` 必须消费）。
- **证据**：
  - `mod+enter` 永远调用 `trigger_composer_submit(..., true)`（`force_queue=true`），`should_queue` 只要存在 `thread_id` 即强制入队。对**空闲**既有线程：消息被加入队列并从草稿以 `ClearIfVersionMatches` 清除；而队列自动出队只发生在 `drain_thread_transitions` 的 `prev_running -> !running` 迁移上（`process_pending_thread_transitions`），空闲线程不会再产生迁移，消息永久滞留队列，只能手点「立即发」。对**运行中**线程：基线 `Ctrl/Cmd+Enter` 语义是绕过队列直接 Steer（WO-134），208 却入队，与基线相反；草稿为空但队列非空时基线是「全部插话/发送队列」，208 `build_active_send_payload` 返回 `None` 无动作。
  - `mod+enter` 的 effect 激活条件只检查 `st.focused && !st.composing && !st.slash_template_modal.open`，未检查 `slash_overlay.open` / `mention_overlay.open` / `open_popover` / `pending_dangerous_permission`。因此在 `/` 或 `@` 浮层打开时按 `Ctrl/Cmd+Enter`，会直接走 `trigger_composer_submit`：队列/直发原始未完成触发文本（如 `/qu`、`@fi`），并把草稿清掉/入队，违背基线「unfinished `/` or `@` trigger can never be submitted or queued」。
  - 同时 `dock.rs:1066` 的 `always_opts` 为 `When::Always += pass_through: false`，`mod+enter` 在浮层/模态打开时仍被 composer 抢占。
- **修复要求**：
  1. 按基线实现 secondary-enter 路由：草稿含可提交内容（文本/批注/图片/文件/已确认斜杠 chip）→ 直接发送/Steer（runner 运行中绕过队列）；草稿为空且队列非空 → 发送/插话全部队列；否则 no-op；
  2. `mod+enter` 及菜单键盘 effect 激活条件增加 `!slash_overlay.open && !mention_overlay.open && !open_popover && !pending_dangerous_permission.is_some()`（以及阻断模态判断），浮层打开时显式消费但不提交；
  3. 增回归测试：空闲线程 `Ctrl+Enter` 必须直发而非卡队列；运行中 `Ctrl+Enter` 必须 Steer 而非队列；`/`、`@` 打开时 `Ctrl+Enter` 零 `SubmitPrompt`/零入队。

---

## 二、P2 缺陷与完整性/覆盖问题（不单独阻断，但建议本轮一并修）

| 编号 | 问题 | 位置与证据 | 建议 |
|---|---|---|---|
| P2-1 | `StaleLocked` 仅删除可解锁，重绑不清锁，与注释/需求不符 | `state.rs:253-280`：`reconcile_stale_lock_for_draft` 只按 `live_ids.contains(id)` retain 锁 ID；`unlock_stale_annotation` 仅被删除按钮调用（`attachments.rs:736`）；注释却宣称「mutating target/range/quote」会清锁，但没有任何代码比较批注内容或监听 `UpsertAnnotation` 重绑 | 锁存时记录批注不可变指纹（target_item_id/range/quote），reconcile 时对同一 ID 但指纹变化的项解除；或由 210/211 重绑成功后显式调用解锁；补「同 ID 重绑解除锁」测试 |
| P2-2 | Ghost 呈现回执生产链路未接通，且 208 未注册共享回执 hook | `prediction.rs:807-818` `confirm_ghost_frame_presented` 仅被 `tests.rs` 调用；`dock.rs:464-478` 只 `begin_ghost_present_frame` 提交 pending，无任何生产 `confirm` 调用；`contracts/viewport.rs:337` `set_ghost_present_receipt_hook` 在 `app-nsh` 无 208 注册（仅 `bridge/mod.rs:143-157` 清理） | 按 `AUDIT_REPORT_R2 §五` 真实 Present 留在 202/216 验证可接受，但 208 至少注册 receipt hook/暴露按 store 路由的回执入口，避免 202/216 无接口可接；保持「未 confirm 绝不抢 Tab」；补集成占位测试说明 |
| P2-3 | `NextPromptsReady` 到达不重算 ghost plan；尾延迟与本地候选死代码 | `prediction.rs:148-200` 缓存更新后 `mod.rs:132-139` 只 `bump_ghost`，但没有任何 effect 响应 `ghost_rev` 调用 `refresh_ghost_plan_for_active_draft`（只在输入/选区/IME/焦点/循环键调用，`dock.rs:379-500`）；`TAIL_DELAY`/`show_tail` 从未渲染；`refresh_local`、`rekey` 生产零调用 | 增加按 predictions 缓存/活动目标响应重算 plan 的 effect；渲染 pending 尾延迟提示；接入本地历史/变更文件候选加载（或删除无调用死代码与误导注释）；补异步到达后无需输入即显示灰字的测试 |
| P2-4 | `layout_rev` 变更未同步失效 tracker，`on_caret_move`/`on_layout` 不重算 plan | `state.rs:193-198` `bump_layout_rev` 只递增字段；`dock.rs:747-751`（caret）/`1027-1039`（clip layout）仅 bump layout_rev / ghost signal，不调用 `ghost_tracker.invalidate_owner` 或 `refresh_ghost_plan`；旧已呈现 plan 在几何移动后仍可保持 presented key 匹配直到下一次选区事件 | `bump_layout_rev` 同时失效 pending/presented（或调 `ghost_tracker.clear/advance`），并在 caret/clip 变化后重算/清空 `active_ghost_plan`；补几何变化后 Tab 失效测试 |
| P2-5 | `/`、`@` 浮层键盘 effect 缺少焦点/阻断模态门禁，失焦不关闭菜单，抢占全局键 | `dock.rs:1087-1145` 仅检查 `composing` 与 `slash_open/mention_open`，`always_opts` 为 Window + `When::Always` + `pass_through:false`；无 `st.focused`、`!slash_template_modal.open`、`!has_blocking_modal_overlay`；`on_blur`（`dock.rs:778-784`）仅清 ghost，不关闭菜单。打开命令面板/其他浮层时 Up/Down/Tab/Enter/Esc 仍被 composer 抢占，Esc 会先关隐藏的 composer 菜单而非按 Esc 栈顶层 | 绑定条件增加 `focused`、非模板模态、无阻断模态（可复用 parent 的判定或至少 `open_popover`/`pending_dangerous_permission` 等），handler 内部再校验焦点/覆盖层；失焦时关闭或暂停菜单键盘绑定；补与命令面板/模板模态并存的键盘路由测试 |
| P2-6 | 五浮层互斥/外部点击/视口钳制不完整 | `popovers.rs:77-100` 打开工具栏浮层会关 slash/mention，但反向 `slash.rs:295-325` / `mention.rs:186-210` 打开 `/`、`@` 不关闭 `open_popover`；`overlays_host`（`dock.rs:570-592`）可同时渲染 slash/mention + toolbar/usage；外部点击只有 `popovers.rs:123-190` 的 36 DIP 右侧条和 usage 弹层的「关闭」按钮（`usage_bar.rs:702-780`），点输入框或其他区域不关闭；slash/mention/usage 高度固定 `max_h(300/320/420/340)` 未按 viewport 夹紧 | `/`/`@` 激活与模板模态打开时同步关闭 `open_popover`；统一根级外点关闭（scrim 或根监听）覆盖 5+usage 浮层；对 slash/mention/usage 套用 `clamp_composer_popover_list_max_height`；补互斥/外点关闭测试 |
| P2-7 | 用量详情在 `used_percent == None` 时伪造「剩余 100%」 | `usage_bar.rs:874-920` `let used = window.used_percent.unwrap_or(0).min(100)`；未测量时显示绿色满条与「剩余 100%」，违反模块头部「Any unmeasured telemetry field renders as — / 未知 (never fabricated zeroes)」；`format_iso_reset_local_time` 解析失败回显原始字符串而非未知；`render_codex_window_card` 未展示可复用的 `estimate_quota` 估算（仅导出） | `used_percent: None` 显示「未知/—」并隐藏/禁用进度条与估算；解析失败返回「重置时间未知」；在卡片接入 `estimate_quota(...)` 显示「约剩 … / 总 …」或明确由 215 消费并注明 |
| P2-8 | 新建 Agy 会话的权限模式选择/高危确认是静默 no-op | `popovers.rs:767-791` `dispatch_permission_mode_change` 对 `HarnessKind::Agy` 只有 `if let Some(tid)` 分支，`thread_id=None`（新稿）直接无动作；`render_permission_popover_body` 仍允许点选并弹出高危确认，确认后同样无命令、无偏好、无提示；Core 有 `set_agy_new_thread_mode_pref`（`crates/core/src/model/mod.rs:8037`）但冻结契约无对应 `UiCommand`/`UiPreferencePatch` | 向 S 报告缺失共享写入口（或新增 `Custom` 路由由 205/S 消费）；在补齐前在 UI 明示不可用/禁用新 Agy 稿模式选择，不能弹「确认启用」后静默丢弃；补命令捕获测试 |
| P2-9 | 208 与 parent `handle_submit_draft` 双重发前复查，父层二次拒绝会造成状态不一致 | `preflight.rs:60-120` 先调 `review_before_submit`，`Ready` 后 `handle_intent(SendDraft)` → `bridge/dispatch.rs:3045-3074` 又用新 `request_id` 调一次 reviewer；若 208 得到 `Ready` 后父层此次返回 `NeedPage/Loading/Blocked`，208 已进入 `Dispatched` 分支（`handle_preflight_revalidate_notice` 中已先行 `queue.remove_item`），队列项丢失但实际未发 | 与 S 约定唯一复查点或在 208 `Ready` 后由父层发送路径避免二次复查；若无法改父文件，至少在 `handle_preflight_revalidate_notice` Ready 分支保留可恢复状态（不先永久删除队列项），并在父层拒绝时显示原因/可重试；增加「stub 第一次 Ready 第二次 Loading」回归 |
| P2-10 | 确认斜杠 chip 在预检结果前被清除，阻塞/等待时丢失 chip | `dock.rs:364-370` 在 `submit_with_preflight` 之前 `confirmed_slash_by_draft.remove(&payload.draft_key)`；`submit_with_preflight` 可能返回 `Blocked/StaleLocked/Awaiting*`，此时正文已剥离 `/query`、chip 已丢失；后续重试不再带 slash 语义（仅靠旧快照发送）；`slash.rs:419-432` 也是先插 chip 后派发可能失败的 `MutateDraft` | 仅在 `Dispatched`（或快照确实接管发送）后删除 chip；非 Ready 失败恢复 chip（或保留到快照清除）；`accept_slash_item` 等 `MutateDraft` 成功后/同步校验再写入 chip；补失败保留 chip 测试 |
| P2-11 | `Enter` 提交忽略批注/图片/文件-only 草稿与 Shift 标记 | `dock.rs:787-812` `decide_composer_enter_action(false, false, !submitted_text.trim().is_empty())` 只用文本判定非空且硬编码 `shift_held=false`/`is_composing=false`；纯批注/图片/文件草稿按 Enter 被 `IgnoreEmpty`（发送按钮却允许 `has_valid_draft`）；需确认原生多行 `Shift+Enter` 是否确实走换行；基线 `has_submittable_draft_content` 包含 annotations/images/files/confirmed_slash | Enter 判定改为 `has_valid_draft`（或与发送按钮同源）；结合原生输入实际 Shift 信息（或确认 `SubmitBehavior` 只在无 Shift Enter 触发并注明）；补仅批注/图片草稿 Enter 提交测试 |
| P2-12 | 队列编辑/立即发保真度与 FIFO 行为 | `queue.rs:312-380` `edit_queued_item_in_composer` 只回填文本/引用/批注/图片/文件，不恢复 `confirmed_slash_by_draft` chip，`SetText` 覆盖已有草稿；`queue.rs:322-326` `dispatch_queued_item_now` 失败/等待时 `push_front` 把第 N 项移到队首，改变 FIFO；`process_pending_thread_transitions`（430-452）把 Awaiting 项 push_front 后，下一次 transition 会再次 pop 同一项重复进入复查；`has_blocking_pending_interaction`（469-487）只检查 `active_remote_thread`，非活动远端线程的 pending_interactions 会被忽略仍自动出队 | 编辑时按 payload 恢复 chip/采用明确目标；等待异步复查的队列项从可自动出队队列移出（或标记 pending 跳过 pop）并记录原队列位置；立即发失败恢复原位置；按 owner `(host, thread)` 查 model 的远程 pending_interactions，不限于当前活动远端；补 FIFO/位置/远端 pending 测试 |
| P2-13 | 同步扫描阻塞输入路径与缓存失效缺陷 | `mention.rs:105-128` 在 trigger 更新时同步 `scan_workspace_files`（大仓库阻塞 UI 线程），`is_scanning_files` 从不置 true；`slash.rs:262-268` `installed_skills.is_empty() && !is_scanning_skills` 导致零技能环境下每次击键都重新 `scan_installed_skills`，且工作区切换后缓存不刷新 | 将扫描改为后台任务/节流缓存，记录扫描 root 与是否已扫描（含空结果）；工作区切换清空缓存；避免 `on_change` 同步扫盘；补缓存命中/根切换测试 |
| P2-14 | `@` 候选含当前活动远端线程，远端 `is_current_workspace` 恒 false | `mention.rs:62-100` 仅排除 `active_local_id`，未排除 `active_remote_thread.summary.thread_id`；远端候选 `is_current_workspace: false` 恒定 | 按当前远端 host/tid/workspace 排除与标记当前工作区；补候选排序/排除测试 |
| P2-15 | 旧错误横幅在用户编辑后仍残留 | `dock.rs:1679-1690` `rejection_notice = local_notice.or_else(|| transient.last_submit_rejection.clone())`；`on_change`（`dock.rs:714-721`）只清 `local_notice`，parent `last_submit_rejection` 只在成功提交/某些通知时清，编辑草稿后旧错误仍显示 | 编辑/队列变化时同时清除或仅显示 local_notice；或与 `pending_preflight_review`/版本绑定，过期不显示 |
| P2-16 | 死状态、停止中守卫缺失与生产 `unreachable!()` | `state.rs` `stop_pending_threads`、`cached_plans`、`editing_annotation`、`scanned_workspace_root` 无生产读写；`dispatch_stop_active_turn` 未记录 stop-pending，用户在停止回执前可继续发送/排队（基线 `resolve_composer_actions` 的 `stop_pending` 禁止）；生产代码含 `unreachable!()`：`popovers.rs:142,154`、`dock.rs:1367`（红线精神禁止生产 panic 宏/unwrap/expect）；`dock.rs:1230-1250` Tab handler 持 `state.borrow_mut()` 期间调用 `ref_tab.insert_text`（当前 NSH 为异步 Action，但存在未来/平台同步回调重入风险，建议先释放借用再调用） | 要么接入 stop-pending 守卫/清理死状态，要么删除未用字段；将 `unreachable!()` 改为安全分支；把 `insert_text` 调用移出 `RefCell` 可变借用作用域；静态测试增加 `unwrap/expect/panic/unreachable` 检查 |
| P2-17 | 动态 13px 字号用于非代码标签，边缘触碰 15px 铁律 | `slash.rs:638/1069`、`mention.rs:402` 等 `code_font = px(theme.typo.code_size.max(13.))` 被用于 `@host` 标签、批注 badge（`attachments.rs:592-610`）等非行内代码元素；静态用例仅扫描字面量 `.text_size(px(N))`，扫不到动态 token | 非行内代码标签统一 `>= px(15.)`，仅真正的路径/代码片段用 code_font；静态守卫补充检查动态字号下限或集中封装 `ui_font()`/`code_font()` 助手 |
| P2-18 | `handle_external_file_uris` 超总量上限时已落盘孤儿附件；远端仍对本地路径做 `is_dir` 探测 | `attachments.rs:214-232` 先 `ingest_image_bytes` 写入附件目录，再检查 `MAX_TOTAL_IMAGE_ATTACHMENT_BYTES` 超限直接 continue，已产生None引用磁盘文件；远端分支在 `path.is_dir()` 之后才按 `is_remote` 拒绝 | 先按原始字节/大小预算检查再落盘（或超限删除临时文件）；远端目标在解析路径前/后不触碰本地文件系统直接拒绝本地路径 |
| P2-19 | 测试覆盖与真实行为存在缺口 | `tests.rs` 主要覆盖纯函数/辅助编排，未覆盖：① 生产 `on_change` 先于 `on_selection_change` 时序下的 `/`、`@` 触发（P1-1）；② Ghost owner/draft 版本漂移（P1-4 的 `owner_matches=true` 路径未被测试）；③ 异步复查期间删除/编辑队列项（P1-3）；④ 模型/模板覆盖跨线程隔离（P1-2）；⑤ 父层 `last_submit_rejection` 不清新稿的迟到队列回执（现有用例仅断言 `QUEUED_SUBMIT_ORIGIN_PREFIX`，未真正模拟回执后新草稿保留）；⑥ StaleLocked 重绑路径；⑦ `insert_text` 一次撤销（仅用闭包收集后缀，未验证真实原生 undo）；⑧ popover 外点关闭/互斥、键盘焦点门禁；⑨ Agy 新稿权限确认有命令下发 | 补齐上述回归测试（尤其每个 P1）；静态守卫补 `unwrap/expect/unreachable` 检查；`.workorders/208` 回报中按 S 要求附失败→通过证据 |

---

## 三、必达功能核对矩阵（对照 DISPATCH 1–8 与审查重点）

| 要求 | 结论 | 说明 |
|---|---|---|
| 1. 悬浮光学底坞、多行 Input、动态占位符、计时条、执行计划条、长会话胶囊 | **部分通过** | `dock.rs` 使用 `glass(GlassRole::Dock)`、32x32 Plus/发送/停止图标按钮、`build_composer_placeholder` running/queued 文案、`format_elapsed_stopwatch`/`run_started_at`、执行计划折叠、usage bar 内长会话胶囊；单次挂载且 `<Input>` 不在 dynamic 内重建；但 Enter 非文本草稿提交、stop-pending 守卫、Ctrl+Enter 语义见 P1-5/P2-11/P2-16 |
| 2. 多行 Ghost 预测、呈现守卫、原子 `insert_text`、候选循环、不抢 Tab | **部分通过** | `prediction.rs` 克隆布局、CJK/emoji char 边界裁剪、视觉省略号不入 `full_suffix`、`validate_insertable_suffix`、`accept_ghost_tab_with` 先失效后一次插入、`begin/confirm` 捕获 generation、`is_presented_for` fail-closed、IME/浮层门禁参数与测试齐备；但生产 `owner_matches=true`/不校验 `draft_rev`（P1-4）、生产无 present 回执入口（P2-2）、预测到达/caret 布局刷新缺失（P2-3/P2-4）；`next_prompts` 与 local 候选/尾延迟未接线 |
| 3. `/` 浮层 + 3 字段模板管理器模态 + 危险确认 + `SlashTemplatesUpdated` 同步 | **部分通过** | 统一投影顺序与 core `selectable_items()` 一致；`strip_slash_trigger_for_chip` 与 GPUI 基线逐字一致；模板校验/新建编辑/删除两步确认/`Upsert/DeleteSlashTemplate` 下发/`SlashTemplatesUpdated` bump 有实现；但触发光标陈旧（P1-1）、模板模型/思考全局泄漏（P1-2）、零技能重复扫盘（P2-13）、chip 预检前清除（P2-10） |
| 4. `@` 提及浮层（文件/历史会话/固定消息、IME 守卫、键盘、模糊过滤） | **部分通过** | 目录扫描只收集相对路径；`MentionMenuProjection::build` 过滤；`accept_mention_item` 经 `MutateDraft::SetText` + `AttachReference`；IME 组合关闭浮层；但触发光标陈旧（P1-1）、活动远端线程未排除（P2-14）、同步扫盘（P2-13） |
| 5. 附件/批注架 chips、`DraggedThreadRef` 双落点（空态/底坞）、外部文件拖入/粘贴、`file://` 拒 `thread://`、远端拒本地 | **基本通过** | `attachments.rs` 6 组 chips 渲染器（annotation shelf、confirmed slash、ref、image、file）；`thread_ref_can_drop` 仅接受 `DraggedThreadRef`；`handle_dropped_thread_ref` 读当前可写 owner、`matches_same_thread` 去重、仅 `AttachReference` 不改正文/IME；`parse_dropped_file_uri` 拒 `thread://`/`sb://`/`http(s)`、解码 `file:///`；远端拒图片与本地文件；`paste` 处理 `uris`/`files`/`too_large` 遵循 `MAX_IMAGES`/16MiB；P2-18 落盘/探测小问题；注：空态落点是否另挂在 `206` 空态组件需其配合（`208` 暴露公共 `thread_ref_can_drop`/`handle_dropped_thread_ref` 与底坞 CanDrop，但 `208` 自身未渲染居中空态编辑器——这是 206/208 边界，不因此判 208 不通过） |
| 6. 排队模式（排队/编辑/删除/立即 Steer/逐事件自动出队/关闭密封）+ 唯一发前复查（双槽、无批注直发、缺失 fail-closed、NeedPage/Loading 双桩绝不发、单次重验、版本漂移、StaleLocked） | **部分通过（阻断）** | `install` 已注册 intent handler 且 `QueueDraft/SteerDraft/SteerOrQueue` 均返回 `true`；`drain_thread_transitions` 逐事件判定、A 完成/B 运行/C 手动停止测试通过；`submit_with_preflight` 双槽 stub 测试通过、无批注直发、缺复查器保稿、Loading 不当成功、版本漂移中止、单次 `revalidated_once`、本地触发 `LoadOlderTranscript`；但队列异步复查项删除/编辑仍发送（P1-3）、`handle_preflight_revalidate_notice` 队列分支无漂移校验、双重复查（P2-9）、`StaleLocked` 重绑不解锁（P2-1）、`StaleLocked` 写入 `transient.pending_preflight_review`（`preflight.rs:370-407`）在 Revalidate 失败时清 pending 不完全（StaleLocked 分支不清 `pending_preflight_submit` 是已置 None，但保留 transient 旧 review 可被后续覆盖，需注意） |
| 7. 5 互斥浮层 + 视口夹紧 + 外点关闭 + usage/配额栏/本地时间/estimate_quota | **部分通过** | `toggle_composer_popover` 5 类互斥且同步 `overlays`/`overlay_rev`；`clamp_composer_popover_horizontal/_list_max_height` 纯函数正确并测试；`estimate_quota` / `estimate_quota_backcalc` 与 GPUI 基线一致并重导出；Codex/Agy 重置时间调用 `platform_open::{local_now_ymd_hms, unix_secs_to_local_ymd_hms}`；但外点关闭与互斥缺口（P2-6）、`used_percent=None` 伪造 100%（P2-7）、Agy 新稿权限 no-op（P2-8） |
| 8. `install(cx)` 钩子与单测覆盖 | **部分通过** | `install` 注册 F6 focus consumer（卸载清理 input_ref）、事件 observer、intent handler（含 `DismissOverlay` 全部 composer 目标与 Custom composer ack/finish）、preflight revalidate listener；`mod.rs` 仅 `mount` 由 layout 单次调用；单测 122 通过（S 报告）覆盖纯逻辑与编排队列/复查；但 P2-19 所列真实集成路径缺口必须补测 |
| 远端新建核验确认（R4 §4） | **通过** | `attachments.rs` banner 区分「结束等待」（`finish_expired_create_verification` 保留 unresolved 队列）与「确认无残留」（`acknowledge_unresolved_remote_creates` JSON 或 `host\0sw`，`mod.rs:221-243` 处理 \0 路由，parent 处理 JSON/`host/sw`），测试覆盖仅清指定 `(host, sw)` 不误清无关错误；`finish` 由 parent 转入 `unresolved_expired_remote_creates` 验证通过 |
| 红线：字号、指针、生产 unwrap/expect、token 订阅、RefCell 重入、单次挂载 | **基本通过/有注记** | 静态扫描无 `<15px` 字面量 `text_size(px())`，但动态 `code_font`=13px 用于非代码标签（P2-17）；无活动指针替代 target；无生产 `unwrap()/expect()`，但有 3 处生产 `unreachable!()`（P2-16，红线精神应去除）；无原始 token 行订阅（只订阅 lifecycle observer 与 DomainSignals/selector：`composer_rev/overlay_rev/usage_rev/theme_mode/settings_rev/viewport/workbench_window_active`）；RefCell 逐路径核对未发现已触发的重入借用，但 Tab handler 持 `state.borrow_mut()` 调 `insert_text` 建议改为先释放（P2-16）；`shell/layout.rs:289` 单次 `mount(cx.clone())`，稳定 `<Input>` 在 dynamic 外构造 |

---

## 四、逐条复核说明与最小返修清单

### 建议返修顺序（由 P1 到 P2）
1. **P1-1 事件时序**：修 `dock.rs on_change/on_selection_change` 光标来源与浮层触发重算，并补按平台事件顺序的测试；顺便补 P1-5 的菜单打开拦截。
2. **P1-5 二次 Enter 路由**：实现 `decide_secondary_enter_action` 等价路由（直发/Steer、空稿全发队列、no-op），加入浮层/阻断模态门禁并测。
3. **P1-2 模型/思考/模板配置**：把 override 改为按目标作用域/一次性消费，补 `UpdateThreadConfig` / `UpdateRemoteThreadConfig`，若契约缺远端新稿写入口立即回报 S，不静默假生效；补跨线程/远端隔离测试。
4. **P1-3 队列异步复查漂移**：Ready 前校验队列项存在且 payload 未变（或等待期移出可编辑队列），删除/编辑后必须中止并清 pending；补删除/编辑测试。
5. **P1-4 Ghost owner/draft 隔离**：去掉硬编码 `owner_matches: true`，把 `owner`/`draft_rev`/`selection_utf16` 作为 `can_accept_ghost_tab` 必要参数；活动线程变更/几何变更同步失效 ghost plan 与 tracker；补跨线程与版本漂移拒绝测试。
6. P2 集合（至少修复 P2-1、P2-2 接口、P2-4、P2-5、P2-7、P2-9、P2-10、P2-19 中针对 P1 的回归测试；其余可在复审说明中约定后续单处理）。

### 对已确认通过且值得保留的实现
- `strip_slash_trigger_for_chip` 与 GPUI 基线完全一致；`SlashMenuProjection::selectable_items()` 与 `render_slash_popover` 分组索引顺序一致；`MentionMenuProjection` 顺序一致。
- `prediction.rs` 的 `plan_ghost_with_measure` 使用 char 边界二分裁剪，`GHOST_PREVIEW_ELLIPSIS` 只存在视觉 row；`accept_ghost_tab_with` 先写 `consumed_key` 并 `invalidate_owner` 再调用插入闭包；`PendingGhostPresentFrame` 捕获 `invalidation_generation`；这些逻辑与测试质量好，只是生产门禁/回执接线需按 P1-4/P2-2/P2-3/P2-4 收口。
- `preflight.rs` 的 `PendingSubmitSnapshot` 保存完整不可变 payload/owner/draft_key/version/annotations/queue_id 与 `revalidated_once` 单发门；`CompositePreflightReviewPort` 双槽 stub 测试证明 208 无需回改父文件即可接入 `210/211`；`Loading` 保持非成功并重臂等待下一通知的方向正确。
- `install(cx)` 的 `QueueDraft/SteerDraft/SteerOrQueue` 均返回 `true` 阻断 `bridge/dispatch.rs` 的直接回落，已由测试验证。
- `attachments.rs` 的 `DraggedThreadRef` 去重不改正文、`file://` 解析拒绝 `thread://`/`sb://`/http(s)、远端拒本地文件/图片、配额上限检查与 `render_remote_create_verification_banner` 双确认语义均有代码与测试支撑。
- `usage_bar.rs` 的 `estimate_quota` / `estimate_quota_backcalc` 与 GPUI 基线按输入边界（`used_pct < 1`、`cost < 0.01`、NaN/Inf）一致；Codex/Agy 重置时间严格走 `platform_open` 本地时间助手，满足 WO-205a 约束。

**裁决：`request_changes`（需修复上述 P1-1 ~ P1-5 及对应回归测试后再复审；本轮不具备放行条件）。**
