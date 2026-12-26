REVIEW 213g 2355094f1935e2abeaa4d791b237a61be436ee56 approve_with_notes

# R-213g · Round 1 独立代码审查报告

- **工单**：`213g` — `F-Wave2B` R2 对话流与消息增强阻断项闭环（`B01`/`B02` 消费端 + `B06` + `B07` + `N01`/`N03`/`N04`/`N06`）
- **被审工作树**：`D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213g-wave2b-r2-transcript-extras-closure`
- **被审分支**：`wo/213g-wave2b-r2-transcript-extras-closure`
- **基线**：`24df62078d99b5d7c2c4329abcbb0bdf94a62b2f`（`merge-base --is-ancestor` 已核实）
- **被审 HEAD**：`2355094f1935e2abeaa4d791b237a61be436ee56`（`ab645e7` 主体闭环 + `2355094` 字段/夹具对齐）
- **裁决**：`approve_with_notes` — **P0 = 0 / P1 = 0**；遗留仅 P2 级观察项与测试覆盖建议，不阻塞放行。
- **审查方式**：静态审查（只读 `git` / `rg` / `rustfmt --edition 2024 --check`）；**未运行任何 `cargo` / `rustc`**，未修改任何业务源码；唯一写入为本报告。编译与单测结论引用主监督 S 串行实证（`cargo check` 0 告警、`cargo test -p workbench-app-nsh` 3/3 轮 324 passed / 0 failed）。

---

## 一、白名单、干净度与红线

| 检查项 | 结果 | 证据 |
| --- | --- | --- |
| 改动范围严格白名单 | **通过** | `git diff --name-only 24df6207..2355094f` 共 9 文件，全部位于 `crates/app-nsh/src/features/{transcript,message_extras}/**`；无 `contracts/`、`store/`、`bridge/`、`shell/`、`workspace/` 等越界 |
| 工作树干净 | **通过** | `git status --short` 无输出 |
| 空白/冲突残留 | **通过** | `git diff --check 24df6207..2355094f` 无输出 |
| 格式 | **通过** | 独立复核 9 份 `.rs` `rustfmt --edition 2024 --check` 全部退出码 `0`（与 S 记录一致） |
| 生产代码红线（`.unwrap()` / `.expect` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`） | **通过** | 对 7 份生产文件的新增行做模式扫描，0 命中；未新增 `#[allow(...)]` / `#[cfg(test)]` 逃逸 |
| `RefCell` 重入 | **通过** | 新增 `borrow_mut` 均在短块内闭合后才 `dispatch` / `notify`（见 §三.1、§三.2）；`PageOutcomeBus` / `PreflightCancelBus` 均先快照监听器再回调 |

---

## 二、逐项对抗核查

### 1. `B01` & `B02` 消费端（`210` `message_extras` + `207` `transcript`）

**210 侧（`features/message_extras/{mod.rs, preflight.rs}`）**

- **权威总线接入 + 消费者隔离**：`mod.rs:472-535` 在 `install(cx)` 订阅 `cx.store.page_outcomes`。
  - `Landed`：先 `notice.consumer != PageConsumer::Transcript || direction != Older` 直接 `return`，`LibraryInspector` 落地 100% 忽略；再 `record_landed_older_outcome` 并调用 `notify_preflight_page_loaded_with_outcome(..., Some((notice.generation, notice.cursor_seq)))`，随后 `reconcile_pending_rail_jump`（与旧 CoreEvent 路径职责等价，未丢 rail 对账）。
  - `Failed`：**先**无条件 `record_failed_page_outcome(notice.host_id.is_some(), notice.direction, reason)`（含 `LibraryInspector`，用于同帧吞掉尾随无目标 `CoreEvent::Error`），**再**按 `consumer == Transcript && direction == Older` 过滤，调用精确目标版 `notify_preflight_page_error_for_target`（`preflight.rs:756-823`）——只按 `notice.(host_id, thread_id)` 定位并置 `PageLoadFailed`，不再读 `last_dispatched_local_older_thread`，不会把在途 `A` 的错误张冠李戴给排队 `B`。
- **`N01` 取消贯通**：`mod.rs:537-543` 订阅 `cx.store.preflight_cancelled` → `cancel_preflight_request_by_id`（`mod.rs:280-288`）同时清 `pending_preflights` 与 `preflight_budgets`；`preflight.rs:1159-1164` 在续页前还兜底校验 `tracked_in_store_context && ui.preflight_context(request_id).is_none()` 直接丢弃不续页。`UiStore::remove_preflight_context` / 512 容量淘汰都会 `preflight_cancelled.notify`（`store/mod.rs:2441-2481`），路径真实。
- **同帧去重不双重扣预算**：reducer 中 `EmitPageOutcome` 一律在 `NotifyObservers` 之前入队（`bridge/reducer.rs:772/958/2793` 与 `3731`），pump 按 `effects` 顺序 `apply_ui_effect_immediate`（`pump.rs:678-681`），因此 `page_outcomes` 必先于 `CoreEvent` 观察器触发。210 的 CoreEvent 观察器以 `consume_landed_older_outcome(None, thread_id, earliest_seq, latest_seq, items.len())` 判定「同帧已由总线消费」并 `return`（`mod.rs:553-566`）；远程 `RemoteThreadResynced` 同理以 `items.first()/last()/len()` 消费（`mod.rs:641-656`），与 reducer 发出的 notice 字段（`reducer.rs:2793-2806`：`items.first().map(item_seq)` / `items.last().map(item_seq)` / `items.len()`）逐项一致，**无双扣**。`notify_preflight_page_loaded_with_outcome` 另以 `last_consumed_outcome == Some((generation, cursor_seq))` 对重复投递二次防重（`preflight.rs:1165-1174`）。
- **`B01` 远端同游标**：`is_older_page_already_active_for`（`preflight.rs:710-728`）与续页派发前检查（`preflight.rs:1324-1334`）统一改用 `PageCoordinatorState::is_page_active_for(Transcript, host_id, thread_id, Older, before_seq)`（`store/mod.rs:585-639`，覆盖本地/远端 in-flight、pending-dispatch 与 FIFO 溢出队列），同游标第二笔远端预检不再误剪第一笔有效等待。
- **`B02` 同步失败即时 `Blocked`**：`preflight.rs:465-495` 先插 `pending` 再派发，派发返回后立即复查 `preflight_budgets[budget_key].terminal`，若是 `PageLoadFailed` 则 `clear_preflight_tracking` 并直接返回 `PreflightReviewOutcome::Blocked`，不会让 208 进入 `NeedPage` 死等待。派发链路 `dispatch_intent` 在 `emit_intent == None` 时同步走 `handle_intent`（`message_extras/mod.rs:196-203`；全仓无 `set_emit_intent` 生产赋值），无通道 / `Disconnected` 在 `dispatch_tracked_read_command` 栈内同步触发 `fail_all_reads_on_disconnect` → `notify_failed_pages` → `page_outcomes` → 精确 `PageLoadFailed`，因此同步分支真实可命中；异步断连、背压耗尽（`on_read_track_released(Some(reason))`）、`Lagged` 均经同一 `Failed` 通知让 208 退出等待。
- **`PageOutcomeNotice` 身份自洽**：`failed_page_outcome` 与 `Landed` 均由 `ActivePageRequest` 生成，携带 `consumer / host_id / thread_id / direction / generation / cursor_seq`；本地错误分支 `older_in_flight.take()` 的 `req` 即真实在途请求，`reason == message`，与 210/207 的 `consume_failed_page_outcome_for_core_error` 精确串匹配。

**207 侧（`features/transcript/stream.rs`）**

- `install_transcript_hooks` 步骤 4 订阅 `page_outcomes` → `handle_page_outcome`（`stream.rs:1895-1933`）：
  - `Landed`：仅 `Transcript` 记账（供同帧 CoreEvent 消费，避免 `is_accepted_local_transcript_page` 因并发晋升误杀）；
  - `Failed`：先记账（含 `LibraryInspector`，用于同帧吞掉 `CoreEvent::Error` 兜底），再仅对 `Transcript` 调 `clear_failed_pagination_for_target`（`stream.rs:1935-2030`），按精确 `(host_id, thread_id, direction)` 清 `pending_older` / `pending_until_seq` / `pending_newer_thread_key`、等待该目标的 `pending_focus_locate` 与 `active_reveal`，并给出清晰 Warning Toast。
- `CoreEvent::OlderTranscriptPageLoaded` / `NewerTranscriptPageLoaded` 观察器先 `consume_landed_page_outcome`，命中即信任总线（跳过启发式守卫）继续正常分页更新（`stream.rs:2108-2120, 2141-2153`）；`CoreEvent::Error` 先 `consume_failed_page_outcome_for_core_error` 命中即 `return`，不再凭 `active_local_tid` 误伤活动会话（`stream.rs:2614-2620`）。
- `pagination.rs` 新增 `prepare_load_older/newer_for_active_thread`、`prepare_reveal_request`（`pagination.rs:215-368, 444-496`），调用方在释放 `pagination.borrow_mut()` 之后才 `cx.dispatch`（`stream.rs:1470-1495, 1516-1538` 及全部渲染回调 `3387/3552/3857/3896/3908`），消除同步失败回调重入 `pagination` 的 `RefCell` 冲突。

**实证覆盖**：`message_extras/tests.rs:3600-3944`（`wo213g_b01_...`）经真实 `PumpDriver::process_frames` + reducer + `page_outcomes` 跑通：A/B/C 并发（A 在途、B 队头、C FIFO 溢出）→ A 落地 `Landed` 唤醒 701 并自动晋升 B → 无目标 `CoreEvent::Error` 仅判 B（702）`Blocked`、C（703）保持未误锁并被晋升 → 同线程 `LibraryInspector` 失败不触发 210 通知 → 远端同游标两笔只派 1 次且两等待者都被通知 `Ready`。`message_extras/tests.rs:3946-4147` 覆盖同步无通道直接 `Blocked` + 手动重试、背压 8 次耗尽、异步 `fail_all_reads_on_disconnect`、`SubscriberFrame::Lagged` 四类无 Core 页事件终态。`transcript/tests.rs:5105-5329` 覆盖 207 的检视器同线程 / 后台线程错误零误伤、同步断连、背压耗尽、异步断连与 `Lagged` 清理 + 手动重试。

### 2. `B06`（`features/message_extras/annotations.rs`）

- `AnnotationPopoverState` 新增 `primary_row_key`（`annotations.rs:82-95`），`build_popover_state_for_existing_annotation`（`annotations.rs:110-131`）用 `mounted_row_key.origin/thread + ann.target_item_id` 构造主锚点，`row_key` 仍表示挂载展示行；高亮点击 `open_popover_from_highlight_click`（`:133-158`）与芯片点击 `open_popover_from_chip_click`（`:160-179`）均统一走该构造器，两处旧内联构造已删除。
- `commit_popover_annotation_upsert`（`annotations.rs:181-250`）：
  - 编辑既有批注：从实时 `model.draft_annotations_for(target_owner)` 重读原批注，`DraftAnnotation::new(live.id, live.target_item_id, live.primary_range(), live.quote, next_note).with_extra_ranges(live.extra_ranges)` —— `target_item_id` / `primary_range` / `extra_ranges` / `quote` 逐字节保留，仅改 `note`（保存为去空白 `note`，仅摘录为 `String::new()`）；
  - 兜底（原批注并发消失）与新建批注：一律用 `pop.primary_row_key.item`，**绝不用挂载行 `pop.row_key.item`**；
  - `target_owner` 由 `primary_row_key` 推导（本地 `thread` / 远端 `remote::host::thread`，与 `find_annotation_by_id` / `draft_annotations_for` 键一致），`expected_version: Some(current_draft_version)`；`MutateDraft` 在 `model.borrow()` 作用域结束后派发，无 `RefCell` 重入。
  - 「保存批注」与「仅加摘录 (Q)」两处按钮均改调该函数（`:1278-1292, 1384-1392`）；删除按钮同样改为主锚点 owner + `expected_version`（`:1331-1345`）。
- `/btw`：`dispatch_popover_send_to_btw`（`annotations.rs:1507-1585`）以 `pop.primary_row_key` 为锚：`anchor_rk != host.row_key` 时从 `model` 重新取主锚点消息的 `TranscriptItem`，用主锚点行自身的 `SourceMap`（`ctrl.lookup_row_source_map(anchor_rk)` / mounted fallback）把 `pop.source_range`（主区间原始字节）映射为 UTF-16，再以 `anchor_rk` 构造 `BtwSelectionPayload`（`build_btw_selection_payload_for_row` 内部按 `row_key` 解析 `item_seq`，与 `pop.quote` 自洽）。
- **实证**：`message_extras/tests.rs:4149-4362`（`wo213g_b06_...`）构造 `A("left",0..4) + B("right",0..5)`，分别在 `highlight` / `chip` 两入口从次段 `B` 打开浮层（断言 `pop.row_key == B`、`pop.primary_row_key == A`），逐项断言：(a) 改备注保存后 `target_item_id=="a-msg"`、`source_start==0`、`source_end==4`、`extra_ranges==[(b-msg,0..5)]`、`quote=="left\nright"` 且 210 预检 `Ready`；(b) 仅加摘录只清 `note`、其余不变；(c) `/btw` 载荷 `item_id=="a-msg"`、`start_utf16==0`、`end_utf16==4`。覆盖到 DISPATCH 要求的全部次段入口与三类动作。

### 3. `B07`（`features/transcript/{coords.rs, stream.rs}`）

- `coords.rs:905-935` 新增 `FrozenSelectionSpan { row_key, start_utf16, end_utf16, content_version, raw_content_fingerprint, turn_process_state_key }` 与 `OuterTranscriptSelection.{frozen_from_live_event, frozen_origin, frozen_thread_id, frozen_spans}`（`Default` / `from_selection_event` 兼容旧构造）。
- 捕获当刻冻结：`stream.rs:485-620` `capture_frozen_selection_spans` 在 `parse_selection_event` 末尾（`:470-481`）对「单行选区」与「跨行/跨展开 `TurnProcess` 选区」分别用捕获时 `last_projection` 解析真实 `RowKey`、`content_rev`（`ui.rows` slot）、`raw_content_fingerprint_for_item`（FNV-1a over `kind_tag + byte_len + raw bytes`，`stream.rs:2771-2798`，不依赖 `RowSlot` 存在）与 `turn_process_state_key`。
- 校验（`build_structured_selection_payload`，`stream.rs:873-945`）：`frozen_from_live_event == true` 时**完全不再按 `anchor.key`/`focus.key` 数字下标查新投影**，逐项复核：(1) 活动 `(origin, thread_id)` 与冻结一致；(2) 每段 `span.row_key.item` 仍存在且仍可批注（按稳定 `item_id` 查，不依赖下标 → 顶部补页后仍精准命中原消息 `A`）；(3) 当前 `content_rev == span.content_version` 且 `raw_content_fingerprint` 一致；(4) `TurnProcess` 段要求 `expanded_turn_processes` 仍含其 `state_key`；(5) `SourceMap` 存在且 `end_utf16 <= plain_len()`。任一失败即 `invalidate_stale_outer_selection`（清 `outer_selection` + 回收 `overlays.annotation_popover_open`）并返回 `None`，调用方弹 Warning 要求重选，**0 错绑、0 静默猜测**。`frozen_from_live_event == false` 保留原回退逻辑供既有单测兼容。
- 折叠联动：`toggle_turn_process_expanded`（`stream.rs:627-644`）切换后若 `outer_selection.frozen_spans` 关联该 `state_key` 立即 `clear_outer_selection`；两个 `toggle_turn_process` 入口（intent 与行回调 `stream.rs:3064, 4249`）已统一改调该函数。
- **实证**：`transcript/tests.rs:5331-5553`（`wo213g_b07_...`）走真实数字下标 `"0"` 捕获 `A("foo xx foo")` 第二个 `"foo"`（7..10），随后在 `A` 前插入同文旧页 `B("b-old")` 占据下标 `0`，分别触发 `Q`/`A`/`B`：`Quote` 产出 `target_item_id=="a-msg", 7..10`；`Annotate` 浮层 `primary_row_key==A, source_range==7..10`；`SendToBtw` 载荷 `a-msg, 7..10`。随后分别测「同键内容改写 + `bump_content`」对三个动作全部拒绝、清空 `outer_selection`、回收 `annotation_popover_open`、零派发；以及「展开 `TurnProcess` 选中子项 → 折叠（含 `toggle_*` 与直接移除集合两路）」均被拒绝并清理。

### 4. `N01` / `N03` / `N04` / `N06`

- **`N01`**：见 §二.1；实证 `message_extras/tests.rs:4364-4460`（`ui.remove_preflight_context(991)` 后 210 `pending_preflights`/`preflight_budgets` 立即清空，后续旧页到达不续页、不发 `PreflightRevalidateNotice`）。
- **`N03`**：`preflight.rs:543-613` `source_slice_matches_quote` 先做原判定，失败后仅对**原文侧**做 `decode_common_html_entities`（`&amp; &lt; &gt; &quot; &apos; &nbsp;` + 合法十进制/十六进制 `&#…;`/`&#x…;`，遇未知/畸形序列原样保留，`&` 非实体不吞字符，UTF-8 边界有 `is_char_boundary` 保护）再 `collapse_whitespace` 与 `quote` 比对；`StaleLocked` 与区间越界校验未放松。实证 `message_extras/tests.rs:4461-4580`：`a &amp; b &lt;c&gt; &#39;d&#39; &#x26; e` 选 `&` 与整句均 `Ready`，原文改为 `a | b  ` 后仍严格 `StaleLocked`。
- **`N04`**：`watch_notice.rs:816-836` 在 `inspect_approval`（`branch.fact == BranchFact::Pending`，该 fact 仅在 `p.kind == Approval` 时产生，见 `:577`）的 `Warn` 分支补发 `ACTION_DOMAIN_WORKSPACE / ACTION_INSPECT_APPROVAL`（携带目标 4 元组，`interaction_id` 缺失时为空串）。211 侧 `inspect_approval_by_quad`（`workspace/mod.rs:608-636`）未命中时执行 `clear_selected_pending()` + 打开 `Review(Pending)` + 警告 Toast；`decode` 失败分支同样清空（`workspace/mod.rs:1935-1959`）。因此点击已知过期 `Y` 会清掉先前展示的有效 `X`，且不会自动提交 `X`。实证 `transcript/tests.rs:5556-5660` 断言发出 `InspectApprovalPayload(Y)` 四元组精确匹配。
- **`N06`**：`stream.rs:1198-1203` `cancel_active_reveal` 同步 `*self.pending_focus_locate.borrow_mut() = None;`；滚轮（`stream.rs:3852`）、滚动条拖动（`stream.rs:3839`）、新定位/新 reveal（`1520/1606/1718`）、卸载清理（`3200`）均走该入口；内部错误路径保留 `cancel_active_reveal_only`（`2027/2727`）以免误杀仍在续页的 `focus_locate`。实证 `transcript/tests.rs:5661-5720`：`handle_focus_locate` 挂起后 `cancel_active_reveal` 立即清空 `pending_focus_locate`，迟到旧页含目标词到达后 `pending_reveal_annotation` 仍为 `None`、`active_reveal` 为 `None`（不抢视口）。

### 5. 期外豁免确认

`B02` 右栏 `LibraryInspector` 分页未送达回收、`N04` 211 接收端、`N05`/`N07`/`N08`/`N10` 属并行工单 `213h` / `features/workspace/**`，未计入本单缺项；本单改动零触碰 `features/workspace/**`。

---

## 三、P2 观察项与测试覆盖建议（不阻塞放行）

1. **（P2，207 误提示）`clear_failed_pagination_for_target` 未区分「被取代/过期丢弃」类 `Failed` 原因**  
   `dispatch.rs:4904`（`"被更新的同会话分页请求取代"`）与 `reducer.rs:815/823`（`"分页回执已过期，已丢弃"` / `"分页回执与当前会话窗口不连续，已丢弃"`）都会发出 `PageOutcomeKind::Failed`。207 目前对所有 `Transcript` `Failed` 一律清 `pending_older` 并弹「加载更早历史失败（…），请重试」Warning。若同一线程刚发出的新请求在派发栈内取代了旧 `pending_dispatch`，新请求的 `pending_older` 会被同帧清掉并出现一条误导性失败 Toast（协调器去重保证不会重复发包，旧/新页落地后状态自愈）。建议对「取代/过期」类 reason 仅做静默清理（不弹 Toast，或在清理前用 `is_page_active_for` 确认该线程当前无活跃请求）。影响仅限瞬时提示与 loading 指示，无错发/错绑。

2. **（P2，兜底记录残留）`recent_failed_page_outcomes` 无帧边界老化**  
   210（`mod.rs:335-370`）与 207（`stream.rs:1846-1889`）的失败记录队列上限 32，仅在匹配消费时移除。`fail_all_reads_on_disconnect` / `Lagged` 会成批写入却无尾随 `CoreEvent::Error`，这些记录会滞留。若日后出现一条 `(is_remote, direction, reason)` 字符串完全相同的真实 `CoreEvent::Error`，兜底观察器会被跳过。reducer 路径下该错误自身已先发出权威 `Failed` 通知并精确处理，故当前无功能损失；建议在帧末/下一次 `CoreEvent` 观察器批量清空或为记录补上 `thread_id` 维度。

3. **（P2，测试覆盖缺口，非缺陷）**
   - `B01` 的「第三笔覆盖尚未出队的 B」（同线程 `pending_dispatch` 被替换 → `replaced_pages` 通知）未直接构造，现有测试覆盖的是 `C` 进入 FIFO 溢出队列的形态；
   - `B07` 的 `raw_content_fingerprint` 独立检出能力（仅改原文、不递增 `content_rev`）未单独断言，现有用例同时改原文并 `bump_content`；
   - `B06` 仅覆盖 2 段跨消息批注的次段，3 段以上批注的中间/末段未单测；
   - `N01` 仅测 `remove_preflight_context` 主动取消，512 容量淘汰路径（走同一 `preflight_cancelled` 总线）未单测；
   - `N06` 直接调用 `cancel_active_reveal` 而非经滚轮/拖拽回调（两者调用同一入口，已静态核实）。

4. **（信息）`N03` 归一化语义**：`&#38;` 等与 `&amp;` 语义等价的实体改写会被视为未篡改（可见文本一致），符合 `N03` 仅对齐显示映射、不放松真实篡改的意图。

---

## 四、结论

- 白名单、干净度、格式与生产红线全部通过；`B01`/`B02` 消费端、`B06`、`B07`、`N01`/`N03`/`N04`/`N06` 均已在真实 `dispatch → reducer → page_outcomes → observer → 208/207/210` 链路上闭环并有对应回归用例；主监督 S 串行 `cargo check` 0 告警、3/3 轮 324 passed / 0 failed 与静态结论一致。
- **P0 = 0 / P1 = 0**，判定 **`approve_with_notes`**；§三 的 4 条 P2 观察项建议在后续 `213h` 或 Wave 2C 顺手收口，不阻塞本单合入。
