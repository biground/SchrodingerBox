REVIEW 207 57874af2fef5a3cbaaaa5ac767ab36a884651d1b request_changes

# WO-207 Round 1 独立代码审查报告（R-207）

- 工单：`207` — Wave 2A 对话流、流式性能、坐标与分页、链接、看门狗/Watch 提示（`features/transcript/**`）
- 分支：`wo/207-feature-transcript`
- 被审 HEAD：`57874af2fef5a3cbaaaa5ac767ab36a884651d1b`
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查方式：只读源码/契约/基线对照，未修改任何业务源码，未运行 `cargo` / `rustc`
- 结论：**request_changes**（存在虚拟列表行回收/结构更新失效的 P0 阻塞缺陷，以及多处 P1 功能/数据/安全缺陷）

---

## 0. 范围与基础核验

已独立核对：
- `git diff --name-status 209552c55e367bcc871d5cdb8b0133e024a56af9..57874af2fef5a3cbaaaa5ac767ab36a884651d1b` 严格为 `crates/app-nsh/src/features/transcript/**` 下 10 个文件（9 新增 + `mod.rs` 修改），0 触碰冻结父文件；白名单要求满足。
- 生产文件中无 `unwrap()` / `expect(` / `panic!` / `unreachable!` / `todo!` 调用（grep 核验）。
- 生产文件中无 `sidebar_rev` / `workspace_rev` 订阅，无 `< 15px` 的字面 `text_size(px(...))`；字体均走 `.max(15.0)` / `.max(13.0)`。
- `mod.rs` 仅导出 `install` / `mount` 与字体地板 helper，`shell/layout.rs` 仍只单次调用 `features::transcript::mount`。
- `coords.rs` 的 `format_user_message_markdown` 与 GPUI 参考 `crates/app/src/thread/annotations.rs:648-957` 除注释/排版外逐语句一致；多空行采用参考基线同款 `<br>` 策略（基线注释明确写“without introducing spaces or `&nbsp;`”），不是缺陷。
- 207 的 121 项测试据 S 串行核验通过；本轮审查不重复运行 cargo/rustc。

---

## 1. P0 阻塞缺陷

### P0-1 虚拟列表行槽内容不随 `Position` / `projection` 响应式更新，滚动回收与同数量结构变更会显示错行/旧行

**位置**：
- `crates/app-nsh/src/features/transcript/stream.rs:1301-1344`（`count_memo` 与 `list(...).key_at(...)` 绑定，以及 row 闭包）
- `crates/app-nsh/src/features/transcript/stream.rs:977-984`（`projection = computed(...)`）
- `crates/app-nsh/src/features/transcript/row.rs:366-441`（`build_transcript_display_projection`）
- NSH 虚拟列表契约：`third_party/nsh/nsh-core/src/element/virtual_list.rs:226-240`、`third_party/nsh/nsh-core/src/core/list.rs:35-41`、`third_party/nsh/nsh-core/src/core/components.rs:7746-7760`

**问题事实**：
1. `count_memo = computed(move || projection.with(|p| p.rows.len()))` 只在行数变化时发出通知（`computed` 使用 `PartialEq` 比较，NSH `write` 相等即不通知，`reactive.rs:1779-1789`）。
2. `key_at` 内使用 `projection.with_untracked(...)`（`stream.rs:1336-1341`），完全没有订阅 `projection`；NSH `key_at` memo 只通过 `count_src.get()` 和 `key_at(0)` 收集依赖（`components.rs:7463-7530`），因此**行数不变但行结构/键变化时，列表不会重算 key diff，也不会更新任何 cell**。
3. 更关键的是，`list(count_memo, move |at: Position| { let idx = at.index(); let row_opt = projection.with(|p| p.rows.get(idx).cloned()); ... })` 的 row 闭包在 cell 创建时一次性执行，`at.index()` / `projection` 的读取都不在 `dynamic` 或其他响应式绑定中。NSH 列表契约明确写着：cell 内容只创建一次；当 cell 被回收到另一行时，只改变 `Position` 信号，要求行内容在响应式绑定里读取 `at.index()` 重新求值（`virtual_list.rs:226-240`；`components.rs:7746-7760` 在 `cell_owner` 存活时仅 `row.set(index)`，不会重建内容）。
4. 行闭包捕获的 `TranscriptDisplayRow`（尤其 `Single { transcript_index }`、`ToolGroup { range }`、`TurnProcess { range, items }`）在后续 prepend/页替换后 raw 索引会变化，但 cell 仍持有旧 `display_row`，`render_tool_group_row` / `render_turn_process_row` 会按旧 range 切片，显示错项或空行。

**可复现影响**：
- **滚动对话流**：cell 槽位被虚拟列表绑定到新的行 index 后，内容仍是首次绑定的旧行，滚动会重复旧消息/看不到新加入的消息（核心对话流不可用）。
- **相邻工具调用合并**：先有 `[User, ToolCall t1]`（2 行，key `[u1, t1]`），追加相邻 `t2` 后投影变为 `[User, ToolGroup(t1..t2)]`（仍是 2 行，key 仍是 `[u1, t1]`）。行数不变、key 不变，列表不通知；index 1 的 cell 仍停留在旧的 `render_single_item_slot(t1)`，**t2 完全不显示**，直到切线程或 cell 被卸载重建。
- **整页替换同数量**（`ThreadTailPageLoaded` / rollback / resync 等）：`projection` 更新后行数不变时，`count_memo` 不通知、`key_at` 不追踪；旧 cell 的 `item_id` 查找失败会渲染成空行，新项不出现。`refresh_mounted_thread` 反而只 bump 旧 RowKey 槽位。
- **prepend 后已存在 ToolGroup/TurnProcess**：即使行数增加触发 key memo，旧 key 的 cell 内容中的 raw `range` 也还是 prepend 前索引，展开/摘要会错位。

**修复要求**：
- row 闭包内必须以响应式方式读取 `at.index()` 与当前 `projection`（例如包一层 `dynamic(move || { let idx = at.index(); let disp = projection.with(|p| p.rows.get(idx).cloned()); ... })`），保证 cell 被回收/索引移动时重建正确行内容。
- `key_at` 必须让 NSH key memo 订阅 `projection`（使用 tracked `projection.with(...)`，或把结构签名编入 key/额外的结构 revision 信号），并在推导 key 时纳入结构类型/范围签名，确保 `Single -> ToolGroup`、`ToolGroup` 范围变化、`TurnProcess` 成员变化、同数量页替换都会产生 key/diff 更新。
- `compute_display_list_patch` 当前仅存在于 `row.rs:446-499`，生产路径完全未使用；需要真正接入或在 NSH 模型下等价实现结构更新传播。
- 增加真实挂载 NSH `list` 的集成级测试：多行超过视口的滚动回收、相邻工具调用由 Single 进 ToolGroup、同数量页替换、prepend 后 ToolGroup/TurnProcess 切片。

---

## 2. P1 实质缺陷

### P1-1 ToolGroup / TurnProcess 行仅订阅首成员 RowSlot，非首成员更新与折叠内坐标为陈旧

**位置**：
- `crates/app-nsh/src/features/transcript/row.rs:1184-1297`（`render_tool_group_row`，仅 `ensure_slot(lead_key)` 并只读 `slot.content_rev/meta_rev`：1190-1199）
- `crates/app-nsh/src/features/transcript/row.rs:1299-1460`（`render_turn_process_row` 同样只订阅 `range.start` 对应 lead slot：1306-1315）
- `crates/app-nsh/src/features/transcript/row.rs:1419-1438`（展开 TurnProcess 的 Single 子项以 `content_rev = 0`、每次新建未注册的 `TextViewAnnotations` 直接 `render_transcript_item_body`）
- 更新侧只按真实 item RowKey bump：`crates/app-nsh/src/bridge/reducer.rs:96-150, 1275-1276, 2498-2502`

**问题事实**：
- reducer 在流式 reasoning/tool output/upsert 时只 `mark_row_content/meta(RowKey(item_id))`。ToolGroup 与 TurnProcess 都只读取首成员 key 的 `RowSlot`，第 2 个及以后工具调用状态/输出/交互卡更新不会触发该组行 dynamic 重算，组头摘要、状态点、耗时、展开卡片都停在旧状态。
- 即使展开 TurnProcess，其子项没有自己的 `RowSlot` 订阅；`content_rev` 固定 0，子项每次新造 `TextViewAnnotations`（未经过 `on_register_annotations`），导致子项的 210 附加层、reveal、复制/状态刷新只能依赖父行首 slot，非首项更新失效，reveal 也无法在 `mounted_annotations` 中找到该行注解实例。
- 这正是任务要求的“RowSlot 仅按行键更新/读该行独立槽”在聚合行上的遗漏。现有测试只测单行 `render_single_item_slot` 的 slot 局部性，未覆盖组/过程行成员更新。

**修复要求**：
- 为聚合行订阅全部成员 RowKey 的槽位（或引入聚合槽/结构 revision，并在成员 bump 时同步 bump 聚合 key），保证任意成员内容/元数据变化都驱动该行更新；子项使用稳定的每 item RowSlot 与注册到 controller 的同一 `TextViewAnnotations` 实例。

### P1-2 RowHostMeta 在 cell 创建时一次性缓存，线程状态/模型/归档变化后编辑与分叉守卫失效

**位置**：
- `crates/app-nsh/src/features/transcript/stream.rs:1836-1922`（`build_row_host_meta` 一次性读取 model 的 `harness/model_label/is_archived/is_idle/allow_fork/thread_active`）
- `crates/app-nsh/src/features/transcript/stream.rs:1307-1319`（仅 cell 创建时调用 `build_row_host_meta`）
- `crates/app-nsh/src/features/transcript/row.rs:1791-1798`（用户消息编辑按钮只依赖缓存的 `meta.harness/is_remote/is_archived/is_idle`）
- `crates/app-nsh/src/features/transcript/row.rs:2195`（分叉按钮只依赖缓存的 `meta.allow_fork`）
- `crates/app-nsh/src/features/transcript/stream.rs:179-199`（`begin_inline_edit` 无任何空闲/归档/远端/引擎/授权校验）；`stream.rs:220-231`（`submit_inline_edit` 也不重新校验）

**问题事实**：
- `is_idle` 在 `build_row_host_meta` 时由线程状态计算一次。线程从 Idle 进入 Running 时，已挂载用户消息 cell 不会重建，`meta.is_idle` 仍为 true，**运行中仍显示“编辑重跑”按钮**；线程从 Running 完成变 Idle 时若 cell 创建于运行中则 `is_idle` 仍 false，按钮永远不出现（直到 cell 回收/切线程）。这直接违反“遵循 `can_show_user_message_edit_button` 规则”的运行中/空闲守卫。
- `begin_inline_edit` / `submit_inline_edit` 没有像 GPUI 参考 `begin_edit_user_message` / `submit_edit_and_rerun_user_message`（`crates/app/src/layout/transcript.rs:3040-3140`）那样再次校验 active remote / archived / harness==Agy / idle / watch wake。通过 stale 按钮或自定义 intent 可对运行中/归档/远端/非 Agy 线程进入编辑并派发 `SubmitRollbackEdit`。
- `is_archived` 变化会使归档线程仍显示编辑/分叉；`allow_fork` 在乐观线程升级为正式线程后也可能陈旧；`model_label` 在线程配置变更（`ThreadConfigUpdated`）后不会刷新，标题模型名长期错误。
- 现有测试只验证纯函数 `can_show_user_message_edit_button` 和直接调用 controller，未覆盖真实挂载 cell 在 `ThreadStateUpdated`/`ThreadConfigUpdated`/归档事件后的表现。

**修复要求**：将行静态身份（harness/origin/thread_id）与易变状态（idle/archived/allow_fork/model_label/thread_active）拆开；易变状态改由响应式信号/每行 meta_rev 驱动重算，或在 `begin_inline_edit` 与 `submit_inline_edit` 中重新执行完整的 `can_show_user_message_edit_button` 等价守卫并拒绝非法操作（不派发 intent）。

### P1-3 远端线程双向分页的 pending 标记只被本地事件清除，首次请求后永久卡在“正在加载”

**位置**：
- `crates/app-nsh/src/features/transcript/pagination.rs:212-238`（远端 old：`pending_older.thread_key = remote.draft_key()`）
- `crates/app-nsh/src/features/transcript/pagination.rs:286-308`（远端 newer：`pending_newer_thread_key = Some(remote.draft_key())`）
- `crates/app-nsh/src/features/transcript/stream.rs:550-616`（只在 `OlderTranscriptPageLoaded(page)` / `NewerTranscriptPageLoaded(page)` 按 `page.thread_id` 清理）
- `crates/app-nsh/src/features/transcript/stream.rs:617-626`（`RemoteThreadResynced` 仅 bump revision，不清理分页 pending）
- 远端分页实际事件路径：`crates/core/src/command/driver.rs:695-729` 将 `RemoteTranscriptPageLoaded` 转为 `CoreEvent::RemoteThreadResynced`（`RemoteResyncReason::OlderHistoryPage/NewerHistoryPage`）

**问题事实**：
- 远端“加载更早/更新消息”响应不会产生 `OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded`，只产生 `CoreEvent::RemoteThreadResynced`；207 的 `RemoteThreadResynced` 分支（stream.rs:617-626）没有清理 `pagination.pending_older` / `pending_newer_thread_key`。
- 因此远端线程第一次点击/触底加载后，`is_loading_older_for(remote.draft_key())` / `is_loading_newer_for(...)` 永远为 true：按钮永久显示“正在加载更早消息…”/“正在加载更新消息…”，`should_auto_load_*` 被 `already_loading` 拦死，后续页无法请求，直到切到别的线程触发 `reset_for_thread_switch`。
- 测试只覆盖了本地 `LoadOlderTranscript`/`LoadNewerTranscript` 路径（tests.rs:1179-1245），未覆盖 remote resync 清 pion。

**修复要求**：在 `handle_core_event` 的 `RemoteThreadResynced` 中根据 `reason`/active_remote draft_key 清理对应 pending_older/pending_newer；同时处理 `RemoteThreadClosed`/切线程清理；新增远端 older/newer 响应清标记与连续翻页测试。

### P1-4 Watchdog 忽略集合不清理、恢复提示无 TTL 清理，可能永久屏蔽后续安全告警

**位置**：
- `crates/app-nsh/src/features/transcript/stream.rs:711-724`（`WatchdogStatusUpdated { alerts }` 仅检测 recovered 并存 prev，不 prune `ignored_watchdog_alerts`，也不清理已过期/重新出现的 recovered notice）
- `crates/app-nsh/src/features/transcript/stream.rs:526-548`（`visible_watchdog_alerts` 用旧 ignored key 永久过滤）
- `crates/app-nsh/src/features/transcript/stream.rs:1520-1588`（`render_watchdog_host` 忽略回调入集合、bump）
- `crates/app-nsh/src/features/transcript/watchdog.rs:263-294, 347-380`（`is_expired` 仅在渲染瞬间判断）
- GPUI 参考行为：`crates/app/src/layout/events.rs:2456-2473` 每次 `WatchdogStatusUpdated` 会把 `ignored_watchdog_alerts` retain 到当前仍存在的告警，并在过期/重新出现时清 recovered；`crates/app/src/layout/mod.rs:2634-2651` 为 recovered notice 设置 TTL 定时清理。

**问题事实**：
- 用户点击忽略一个 `Observing` 告警后，key 是 `(thread_id, discriminant(Observing))`；该告警恢复消失或升级后 key 不会从 `ignored_watchdog_alerts` 移除。之后同一子线程再次进入 `Observing`（无论 `remaining_secs` 为何，discriminant 相同）时，`visible_watchdog_alerts` 直接过滤掉，**看门狗告警永久不再显示**。`Judging` 同理。
- `watchdog_recovered_notice` 只在新的恢复事件发生时有 `Some` 覆盖，没有在过期/告警重新出现时清除，也没有参考实现的 TTL 定时器；除非恰好有其他 `watchdog_rev` 触发重绘，否则恢复分隔线不会按 8 秒自动消失，且切线程不清。

**修复要求**：
- 每次 `WatchdogStatusUpdated` 执行 `ignored_watchdog_alerts.retain(|(id, phase)| alerts.iter().any(|a| a.thread_id==*id && discriminant(a.phase)==*phase))`；同步清理 `expanded_watchdog_alerts` 中已不存在的 thread。
- recovered notice 按参考实现：过期或同一 thread 告警重新出现时清除；安排 TTL 到期后 bump `watchdog_rev` 的定时任务（或在渲染层订阅时钟/一次性 timer），切线程时按参考清理。

### P1-5 远端会话的“运行中页脚计时/等待确认”不随 `RemoteThreadUpdated` 更新

**位置**：
- `crates/app-nsh/src/features/transcript/stream.rs:663-692`（`RemoteThreadUpdated` 只 `Self::bump(self.projection_rev)`）
- `crates/app-nsh/src/features/transcript/stream.rs:1080-1192`（running footer dynamic 仅订阅 `ctrl_f.running_footer_rev`、`ctrl_f.pagination_rev`、theme）
- 对照本地：`stream.rs:730-733` 对 `ThreadStateUpdated` / `TurnMetricsUpdated` bump `running_footer_rev` + `pagination_rev`
- 远端事件模型：`crates/core/src/peer/remote_view.rs`、`crates/app-nsh/src/bridge/reducer.rs:2416-2514` 中 `RemoteThreadUpdated`（含 `ThreadStateUpdated`/`TurnMetricsUpdated`）会更新 `active_remote_thread.summary/state/turn_metrics`，但不会生成 `ThreadStateUpdated` 本地事件。

**问题事实**：
- 远端线程开始运行、等待确认、计时更新、结束时，模型里的 remote thread state/turn_metrics 已变，但页脚宿主不订阅 `projection_rev`，因此远端会话的“工作中… 0秒 / 等待你确认交互…”页脚不会出现、不会走时、也不会在结束后消失，直到别的信号偶然触发整页渲染；这违反“运行中页脚计时”必达功能。
- 同时远端 `ThreadStateUpdated` 事件也未触发 `banner_rev`/`running_footer_rev` 等域信号。

**修复要求**：在 `handle_core_event` 对 `RemoteThreadUpdated` 的 `ThreadStateUpdated` / `TurnMetricsUpdated` / `Interaction*` 等变体 bump `running_footer_rev`（以及需要的 `pagination_rev`/`projection_rev`），或用统一的 thread-state revision 驱动页脚；补充远端运行、等待、结束的页脚测试。

### P1-6 Reveal 注解请求对跨线程/未挂载/折叠行缺少挂载后定位，且 handler + Effect 双启动

**位置**：
- `crates/app-nsh/src/features/transcript/pagination.rs:406-468`（`begin_reveal_request`：目标线程非 active 时直接 `SelectThread` 后 `return (handle,false)`，未在切换后补页/重试；同线程非 resident 时按 `has_older` 请求 old page）
- `crates/app-nsh/src/features/transcript/stream.rs:372-437`（`start_reveal_request` / `scroll_to_resident_item`：scroll 后只有 `mounted_annotations.get(target_key)` 存在时才 `ann.reveal_precise`）
- `crates/app-nsh/src/features/transcript/stream.rs:550-616`（`OlderTranscriptPageLoaded` 中同步调用 `scroll_to_resident_item`，此时 projection/list 还没随新模型完成重挂载；`ThreadSelected`/`ThreadTailPageLoaded`/`RemoteThreadResynced` 未检查 active_reveal）
- `crates/app-nsh/src/features/transcript/stream.rs:782-787` 与 `stream.rs:872-885`（intent handler 与 mount Effect2 都会对同一 `pending_reveal_annotation` 调 `start_reveal_request`；Effect2 的 `last_seen_req_id` 未被 handler 更新）
- `crates/app-nsh/src/features/transcript/row.rs:1419-1438`（折叠 TurnProcess/ToolGroup 内部子项无 intra-row offset 滚动计算，也不注册 annotations）

**问题事实**：
- **跨线程 reveal**：`begin_reveal_request` 发现非当前线程只派发 `SelectThread` 即返回；目标线程 tail page 加载后 `CoreEvent::ThreadSelected/TailPageLoaded/RemoteThreadResynced` 没有任何重入 reveal 逻辑，若目标 item 在更早历史页，永远不会触发补页，也不会滚动到目标。
- **同线程目标行尚未挂载**（虚拟化滚出或首屏外）：`scroll_to_index` 后新挂载的行只拿到 `MessageHostContext::reveal_request_id`，207 本身不会在行挂载后调用 `reveal_precise`（`mounted_annotations` 当时为空），且无重试挂载回调；`OlderTranscriptPageLoaded` 在列表尚未完成 splice/挂载前就尝试 scroll。
- **折叠过程内部 reveal**：只 `scroll_to_index(display_ix)` 到整块 TurnProcess 行顶部，无参考实现的 `estimate_intra_row_offset_for_display_row` 等价行内偏移定位。
- **双启动**：`UiIntent::RevealAnnotation` 先由 dispatch 设置 `pending_reveal_annotation` 并同步走 handler 调一次 `start_reveal_request`（会 cancel/reprotect/可能派发 LoadOlder），随后 mount Effect2 因 `last_seen_req_id` 仍为 0 再次调用 `start_reveal_request`，取消第一次 handle、再次重置 `reveal_cancelled=false` 并重复滚动/派发（重复请求因 pending 守卫侥幸不重复发页），产生不必要闪烁和状态竞争。

**修复要求**：
- 统一单一 reveal 启动入口（handler 仅置请求或同步更新 Effect 已见 req_id；不要双启动）。
- 在 `ThreadSelected`/`ThreadTailPageLoaded`/`RemoteThreadResynced` 后重新评估 active_reveal 并补页/滚动；行挂载后（`render_single_item_slot` 注册 annotations 时或 `reveal_request_id` 可见时）触发对目标 annotations 的 `reveal_precise` 与精确 range reveal。
- 折叠行展开后按目标子项做 intra-row offset 滚动；Target 在折叠过程内也要确保 subitem 有可查询的 annotations 句柄。补充跨线程/跨页/折叠内 reveal 与手动滚动取消的集成测试。

### P1-7 Watch Scheme A 实时分支挂载错误 + 末尾裸监听脉络缺失 + 点击目标语义不完整

**位置**：
- `crates/app-nsh/src/features/transcript/row.rs:1493-1523`（所有 `is_watch_wake_user_message` 都无条件 `append_live_branches`）
- `crates/app-nsh/src/features/transcript/watch_notice.rs:551-598`（`append_live_branches` 实现）
- 无任何 tail live branches 渲染：`stream.rs:1079-1192` 的 footer 仅 watchdog / running footer / newer button，没有 live watch deck
- `crates/app-nsh/src/features/transcript/watch_notice.rs:849-861`（分支点击无条件 `SelectThread`）
- GPUI 参考：`crates/app/src/thread/mod.rs:4787-4789`（仅最后一行且当前不是 wake 时向尾部追加 live branches）、`crates/app/src/thread/mod.rs:4886-4887`（仅 `current_wake() == Some(id)` 的 wake 消息追加 live branches）；`crates/app/src/layout/transcript.rs:3171-3247`（点击需区分待审批 `InspectApproval` / 本地/远端目标不存在或撤销时警告）

**问题事实**：
- 207 对**每一条历史 watch wake 消息**都追加当前活跃子会话的 live branches，会把当前最新子线程状态错误地投影到所有旧 wake 脉络卡上（重复/错乱、与历史终态冲突）；同时参考基线在“当前不是 wake 且位于末尾”时展示的实时子会话监听/待审批脉络在 207 中完全没有渲染（在 wake 到达前的监听阶段用户看不到 watch 协作卡）。
- watch 分支点击忽略 `WatchTarget.interaction`：当分支处于 Pending 审批时，参考会定位右侧待审批 inspector；207 只是打开子会话，丢掉了待审批操作入口。远端/本地目标不存在或被撤销时参考会 toast 警告，207 无条件派发 `SelectThread`（远端甚至缺少 host/thread 校验）。
- `render_watch_wake_notice` 的折叠/展开状态本身按 item_id 维护（基本符合），但 `append_live_branches` 注入历史项使分支列表与实际不一致。

**修复要求**：按 GPUI 语义仅在 `current_wake == Some(id)` 的 wake 卡追加 live branches；在 transcript 尾部（最后一行非 wake 且无当前 wake 时）渲染 live watch 分支 deck；分支点击前按 `resolve_watch_target_action` 等价逻辑判断审批 Inspector / 目标存在性，无效目标给 toast。补充历史多条 wake 与实时子会话/待审批点击测试。

---

## 3. P2 建议/兼容性缺陷（不单独阻塞，但建议一并修）

1. **Legacy XML 注解未解析，破坏 1:1 兼容** — `coords.rs:1000-1007` / `1012-1037` 的 `resolve_display_user_message_annotations` 在 stored_annotations 为空时直接返回原文与空集，缺少参考 `crates/app/src/thread/annotations.rs:1169-1311` 的 `parse_legacy_xml_annotations_for_display` 升级路径；旧持久化消息会在气泡中显示原始 XML 且丢引用/编号注解，并影响 `resolve_numbered_assistant_annotations`。建议迁移 legacy parser 或明确由 210 在进入 TextView 前完成清洗并同步 `effective_annotations`。
2. **可见性签名把折叠过程内子项算作已绘制，且切片边界未保护 first** — `row.rs:184-217` 的 `collect_visible_item_ids` 对 ToolGroup/TurnProcess 直接输出整个 range，折叠状态下子项并未绘制，仍会为隐藏子项签收渲染延迟；另外 `first > last` 只检查了顺序，未检查 `first >= rows.len()`，当上层 viewable 报告越界时 `self.rows[first..=end]` 可能 panic（应同时 clamp `first` 到 `len-1` 或提前返回）。`stream.rs:1506-1526` 依赖该函数做 `R2-07/R7` 零行跳过签收。
3. **链接解析/派发简化** — `links.rs:112-134` 仅支持粗粒度 `file:///`/`file://` 与基础 percent decode，缺少参考 `LocalFileLink::parse` 的行号锚点（`#L10-L20`）、相对路径/可信根与 `#`/UNC 处理；`dispatch_transcript_link` 对远端目标不校验 host/thread 是否存在；`AnnotationAnchor` 分支只发 `annotation_id = format!("anchor-{index}")` 而未像参考 `jump_to_message_annotation_anchor` 那样将 index 解析为前一条 user message 上真实的 numbered annotation ID/target item（若 210 按真实 annotation_id 匹配会跳转失败；若 210 约定按 `anchor-N` 解析需在契约中写明并加端到端测试）。
4. **选区动作 Quote/Annotate 坐标与内容裁剪** — `stream.rs:269-359` 对 `selected_text` 先 `trim()`，Quote 用 `0..selected_text.len()` 伪造源区间，忽略 `OuterTranscriptSelection` 的 anchor/focus UTF-16 偏移与 raw 映射；跨 ToolGroup/TurnProcess 选区只记录首 item RowKey（`stream.rs:1398-1406`），可能产生错误的 DraftAnnotation target/range 或截断首尾空白。建议用真实选区端点通过 `coords` 映射到 raw range 与原文 quote。
5. **Watchdog 可见范围偏离参考 & 状态清理小项** — `stream.rs:526-548` 在本地活动线程时只显示该线程或 parent 匹配的告警，GPUI 参考 `layout/mod.rs:2564-2574` 显示全局 `watchdog_alerts`（当前远端活动时第 527/543 行 `None => true` 又变成全部）。此外 `expanded_watchdog_alerts` 不随告警消失清理，`copied_key` 无自动清除计时（复制后“已复制”长期残留），编辑 `submitting` 立即随 cancel 丢弃且无失败恢复，均属 UI 细节。
6. **分页契约字段未接线（死代码）** — `PaginationState.pending_older.top_anchor` 仅保存（`pagination.rs:224,257`）从未恢复；`last_signed_seq` 只写不读（`pagination.rs:109,1524`）；`DisplayListPatch`/`compute_display_list_patch`（`row.rs:446-499`）生产路径未使用。NSH `ListState` 自带 splice reading anchor 可覆盖常规 prepend，但同数量结构替换与 `top_anchor` 显式恢复需求实际上未接入；需与 P0-1 一起补全或在注释/契约里说明并验证。
7. **折叠过程等待态视觉/选择细节** — `is_process_range_in_live_turn` / `is_thread_waiting_user` 在 `row.rs` 中定义但渲染路径未使用（`row.rs:829-850,858-869`），参考行/工具卡的 waiting_user 高亮态缺失；不影响折叠安全性，但属于 1:1 还原度的 P2 差距。

---

## 4. 已通过/值得肯定项

- 白名单与冻结边界严格：仅 `features/transcript/**` 10 文件改动，未越界。
- 15px 最低 UI 字体与 13px code font 地板通过全部生产文件静态检查；无生产 `unwrap/expect/panic`，无 `sidebar_rev/workspace_rev` 订阅。
- `RowSlot` 基础生命周期/单行局部性/流式行保护与 release/归档清理/行卸载清理在单元测试中覆盖且逻辑清晰（`rows.rs` 本身按挂载槽位 bump，未为未访问历史行预建 owner）。
- `coords.rs` 换行保留用户 Markdown 投影与中文/emoji 双向 UTF-8/UTF-16 映射与 GPUI 基线一致且边界安全（仅 legacy XML 解析缺失需补）。
- CardTargetContext 本地/远端目标构造、`TextViewAnnotations` 同一实例透传（含 spy 验证）与 `wrap_table_scroll_with_viewport_hook` fn 指针保留通过测试；未决交互阻止折叠的 projection 测试通过。
- 用户消息无分叉按钮、仅助手分叉、编辑/取消基本生命周期（直接 controller 调用）通过；Pi 未登录 CTA 解析与调用契约存在。
- 测试数量/覆盖面较大（121 tests），覆盖 slot 局部性、流式保护释放、reveal 基础取消、可见性零行跳过、投影折叠/隐藏结算过滤、Scheme A 解析/排序、Watchdog 步骤/气泡优先级、链接基础解析、静态字体扫描等。

## 5. 测试覆盖缺口（必须补）

1. **真实挂载 NSH 虚拟列表的集成测试**：滚轮/滚动导致 cell 槽位回收、行数不变的 `Single -> ToolGroup`、`ToolGroup` 成员新增/状态更新、同数量页替换、prepend 后 ToolGroup/TurnProcess 的 index 迁移与渲染。当前测试只调用 projection / 单个 render helper，无法发现 P0-1。
2. **ToolGroup/TurnProcess 非首成员更新**（reasoning/tool output/交互卡 resolve）驱动组行重绘与展开子项 annotations 注册/更新测试（P1-1）。
3. **线程状态/配置/归档变化后已挂载用户消息编辑/分叉按钮与 `begin_inline_edit`/`submit_inline_edit` 守卫**测试（P1-2）。
4. **远端 older/newer 分页响应（`RemoteThreadResynced`）清理 pending 与连续两页翻页**测试（P1-3）。
5. **Watchdog 忽略告警消失/升级后新告警重新显示、recovered notice TTL**测试（P1-4）。
6. **远端运行/等待/结束页脚刷新**测试（P1-5）。
7. **跨线程/跨页/折叠过程内 reveal 挂载后滚动与双启动幂等**测试（P1-6）。
8. **多条历史 watch wake 与尾部 live branches、待审批分支点击**测试（P1-7）。
9. `coords` legacy XML 注解解析与折叠状态可见 item ids / 越界 viewable 报告安全测试。

## 6. 最终裁决

首行机读裁决：`REVIEW 207 57874af2fef5a3cbaaaa5ac767ab36a884651d1b request_changes`

不建议合入；请修复 P0-1 与 P1-1~P1-7（至少 P0-1、P1-1、P1-2、P1-3、P1-4、P1-5、P1-6 为必改）并补齐上述测试后再送 R2 复审。
