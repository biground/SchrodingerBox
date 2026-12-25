# WO-210 独立代码审查报告 `R-210`（Round 3 轻量增量复审）

- **审查对象**：`wo/210-feature-message-extras` @ `257fad3af8ff6f3ff40e0f34097246a085a40d4c`
- **上一轮基线**：`0b37e200f9417c805086b5c79d4406b76c074e8e`（`REVIEW_R2.md`）
- **增量补丁**：`.workorders/210/REVIEW_DIFF_R3_INCR.patch`（`0b37e200..257fad3a`）
- **白名单核验**：`git diff --name-only 2f8c992..257fad3a` 严格 7 个 `crates/app-nsh/src/features/message_extras/**` 文件（`annotations.rs` / `lightbox.rs` / `mod.rs` / `preflight.rs` / `prompt_rail.rs` / `table_scroll.rs` / `tests.rs`），`git status --short` 干净，零冻结父文件改动。
- **复验方式**：只读代码 / `git diff` / 静态检索；遵守红线未运行任何 `cargo` / `rustc`（采用主监督 S 串行复验：`rustfmt --check` exit 0、`cargo check` 0 告警、连续 3 轮多线程 `cargo test` `199 passed; 0 failed`）。

## 结论

**Verdict: approve_with_notes**

**P0: 0 / P1: 0 / P2: 10**

R2 的两项阻断 `P1-A` / `P1-B` 及 `P2-8` / `P2-9` 均已被本轮补丁实质闭环；残余仅为非阻塞 P2 边角与性能/生命周期建议，不建议继续阻塞本工单。

---

## 本轮确认修复

### `P1-A` 已闭环：彻底移除 plain 启发式，无 `SourceMap` 一律不伪造偏移 + 强制 RAF 重同步
- `annotations.rs:87-127`：删除 `is_plain_unformatted_text` 及 `utf8_byte_to_utf16_unit` / `utf16_unit_to_utf8_byte` 回退；`raw_range_to_plain_ranges` / `plain_range_to_raw_ranges` 在 `source_map == None` 时严格返回空 `Vec`，不再按 `display_text` 猜测偏移。
- `annotations.rs:283-288`：`deferred_for_sourcemap = source_map.is_none() && saw_any_target_span`；`sync_message_annotations_host`（`:357-386`）额外对 `source_map == None && has_pending_reveal` 也强制 deferred，并在 `try_os().is_some()` 下有界（`MAX_SOURCEMAP_RESYNC_ATTEMPTS=4`）排 `request_animation_frame` 触发 `bump_annotations()` 直至真实 `SourceMap` 就绪；`SourceMap` 就绪后移除 attempts 记录并调用 `set_highlights` / `set_active`。
- 测试覆盖 R2 三个具体反例：`"第一行\n第二行"`（UserMessage `"  \n"` 硬换行 → 首帧 `deferred=true && highlights.is_empty()`，帧 1 精确 `4..7`）、`"第一段\n---\n\n第二段"`（Setext/分隔线 → 首帧 defer，帧 1 `4..7`）、`"    code\n\n第二段"`（4 空格缩进代码 → 首帧 defer）；原 `**bold**` 与 `split_trailing_file_paths` 测试同步改为先断言首帧 defer、再以真实 `SourceMap` 断言精确区间。

### `P1-B` 已闭环（静态多表场景）：移除 `block_index` 启发式，改为按 `(RowKey, markdown_hash)` 独占 1-to-1 绑定缓存
- `table_scroll.rs:214-340`：删除 `block_index` 字段与全部 `block_count` / `TopLevelBlockKind` 启发式；`extract_markdown_tables` 只按文档顺序抽取表格。
- `table_scroll.rs:406-463`：新增 `TableBlockKeyCache`（`markdown_hash` + `bindings`）、`markdown_content_hash`（FNV-1a）；`resolve_table_for_block_key` 对未知 key 只在 `0..tables.len()` 中分配“未被任何其他 key 占用”的下一个下标，全部占用时返回 `None`（不再别名），缓存命中保持稳定；`reset_if_hash_changed` 仅在 Markdown 内容哈希变化时清空。
- `mod.rs:188-199/464-476`：`MessageExtrasController::table_key_cache_for(row_key, hash)` 持有共享 `Rc<RefCell<TableBlockKeyCache>>`，线程切换时 `retain` 清理非当前线程条目；`install_table_viewport_hook` 接收该共享缓存。
- 新增 `wo210_r2_p1_b_loose_list_and_multitable_exclusive_binding_never_swaps` 覆盖 R2 反例：松散列表 `- a\n\n- b` + 两表、列表类型切换 `- a\n1. b` + 两表、Setext `Title\n---` + 两表，并断言 `"1"->0 / "2"->1` 独占与多余 key 返回 `None`。

### `P2-8` / `P2-9` 已修复
- `annotations.rs:501-536` 拆分 `close_annotation_popover_inner(..., invoke_restore_focus)`，新增 `close_annotation_popover_without_focus_restore`；`mod.rs:210-213` 线程切换清理改用静默关闭，不触发旧行 `restore_focus`；`mod.rs:217` 清空 `last_restore_focus`；测试断言切换线程后 `focus_restored` 仍为之前关闭操作累计的 1（不再被旧闭包触发），且 `last_restore_focus == None`。
- `annotations.rs:1064-1089`：`open_popover_from_selection_payload` 在目标消息不存在 / 流式消息 / 非可批注条目 / 空正文时直接 `return false`；不再生成 `${0..quote.len()}` 的悬空区间（命中 quote 走 `find`，未命中仅在 `content` 上按 `min(len, quote.len())` 且回退到字符边界后取非空区间）。

### 其余确认
- 工作树干净、7 文件白名单内改动；生产 6 文件保持零 `unwrap()/expect(/panic!/todo!/unimplemented!/unreachable!`、零 `model.borrow_mut()`、零 `.text_size(px(N))` 字面量、零 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` 触碰。
- `lightbox.rs` 仅删除已废弃的 `block_index: None` 字段适配；`preflight.rs` / `prompt_rail.rs` 本轮无新增改动，R2 已确认的 `P1-2/P1-3/P1-5` 与 `P2-4/5/7/9` 保持有效。

---

## 残余 P2（非阻塞建议）

### P2-1 预检补页重复派发 / 远端未单飞 / 32 步上限可被重验重置（R2 遗留）
- 位置：`preflight.rs:256-305/322-354/398-436`、`features/composer/preflight.rs:196-213`、`bridge/dispatch.rs:2944-3035`。
- 本地首次 `NeedPage` 时 210 经 `ctrl.dispatch_intent(UiIntent::DispatchCore)` 已占 coordinator，208 随后仍发一次本地 `LoadOlderTranscript` 进入 `queued_older_transcript`，首页完成后被 promote 成同游标重复请求；远端 `DispatchCore(LoadRemoteTranscriptPage)` 落 `_ => dispatch_core_command`，未登记 `PageCoordinatorState`，`is_older_page_already_active_for` 对远端永不命中，多 pending preflight 可重复派发；`MAX_PREFLIGHT_PAGE_STEPS` 在 notify → 208 重验 → reviewer 重建 `PendingMessagePreflight` 时 `pages_loaded` 重置为 1，仅限制单批而非总次数。
- 建议：本地侧与 208 去重（或 coordinator 对同游标已完成/在途页 no-op）；远端补同等单飞登记；把 `pages_loaded` 按 `(request_id, draft_key)` 跨重验累计。

### P2-2 `decide_table_horizontal_wheel` / `HorizontalWheelDecision` 仍为生产死代码；`extras_code_font_px` 生产未用
- `table_scroll.rs` 仅测试调用该纯函数；实际横向滚轮依赖 216 context hook。建议删除或标注为契约参考，避免单测覆盖率误判。

### P2-3 灯箱 `kind`/`title` 仍经 207 payload 丢失，依赖全局 `pending_table_lightbox.is_some()` 推断
- `mod.rs:329-362`：`title: None` 使图片 alt/title 丢失；全局槽推断在异步化/重入/残留时可能图/表类型互换。

### P2-4 Prompt Anchor Rail “当前位置”仍恒为最后已加载锚点
- `prompt_rail.rs:762-763` 仍 `compute_active_prompt_anchor_id(..., None, true)`；滚动中 Active 不随视口更新（`PromptRailHostContext` 无滚动位，属契约限制，建议注释明确或后续扩展）。

### P2-5 响应式 reveal 使用过期 `host_dyn.reveal_request_id`；`anchor-N` 链接不再命中高亮
- `mod.rs:483-497` 的内层 `dynamic` 虽订阅 `pending_reveal_annotation`，但 `sync_message_annotations_host` 仍以快照 `host_dyn.reveal_request_id` 为门控：207 未重渲染该行时可能为 `None`（跳过精确高亮定位）或旧 ID（以旧 request_id 调 `reveal_precise`）；`links.rs` 的 `AnchorLinkified` 链接 `annotation_id="anchor-{index}"` 与 `DraftAnnotation.id` 不匹配，精确匹配现在返回 `None` 仅退化为行首定位。
- 建议直接读取当前 `pending_reveal_annotation.request_id` 并校验 host/thread/row；为 `anchor-N` 建立到高亮的索引映射或明确行级兜底。

### P2-6 响应式/布局性能副作用（R2 遗留）
- `composer_rev` 在每次草稿键入 bump，每个 mounted 消息行 inner `dynamic` 均订阅它 → 每次按键全可见行重跑 `sync_message_annotations_host`（扫描 transcript + `set_highlights` 重算所有已挂载叶 + 重建 hover/press 闭包）与 `render_message_annotation_extras`，长会话为 `O(可见行 × transcript 条目)`/按键。建议对高亮建签名 memo 或仅在存在目标批注/草稿批注时订阅。
- `render_message_extras` 对所有非流式消息恒返回 `Some(dynamic)`，无批注时产出 `view().w(0).h(0)` 空子元素；207 用户卡片/助手列均有 `flex_col().gap(px(8.))`，可能引入每条消息额外 8px 间距（建议视觉实测确认并改为不占 gap 的挂载方式）。
- 流式分支（`mod.rs:444-454`）仍每 token 调 `set_highlights(host.content_rev, Vec::new())` 与 `register_row_restore_focus` 哈希插入；可仅在首次/由非空转空时清理。

### P2-7 预检边角分类与事件误触发（R2 遗留）
- `preflight.rs:120-132` 文件预览 / `/btw` 结论批注结构检查后直接 `Ready`，未校验 thread 归属/owner；`:233-241` 越界/非字符边界仍归 `StaleLocked` 而非损坏 `Blocked`。
- `notify_preflight_page_loaded` 在 `NewerTranscriptPageLoaded`、`ThreadSelected`、任意 `RemoteThreadResynced` 上均可能因 `earliest_loaded_seq == last_requested_cursor` 提前 drain 并发 notice，造成“重验→NeedPage→重建 pending/再派发”抖动。

### P2-8 本轮新增边角：`open_popover_from_selection_payload` 新增的 `return false` 路径会遗留 `overlays.annotation_popover_open = true`
- 位置：`features/transcript/stream.rs:383-402` 先写入 `overlays.annotation_popover_open = true` + `dirty.overlay` 再 dispatch Custom；`mod.rs:374-376` 的 `"open_annotation_popover"` 分支仅返回该函数布尔值；`annotations.rs:1064-1089` 新增在目标消息不存在 / 流式消息 / 非正文条目 / 空正文时提前 `return false`。
- 影响：用户在流式消息或切页竞态选区按 `Annotate` 时，浮层不会打开，但 `annotation_popover_open` 保持 `true`（直到用户按 Esc 才会经 DismissOverlay 清除），期间 Shell EscStack/快捷键 guard 误判有浮层存在。
- 建议：在 `open_popover_from_selection_payload` 返回 `false` 路径（或 mod.rs intent handler）同步清 `overlays.annotation_popover_open` 并 `dirty.overlay=true`，或调用 `close_annotation_popover_without_focus_restore`；补对应回归断言。

### P2-9 本轮新增边角：`TableBlockKeyCache` 在 hash 变化后只重绑定“被再次调用的 hook”，部分表行复用时可能错位；缓存/焦点映射按行只增不减
- **错位场景**：`reset_if_hash_changed` 在 Markdown hash 变化时清空 `bindings`，但 TextView 增量解析会复用指针未变的共享 `SharedBlock` 行元素，旧表的 hook 闭包不会再次执行；若同一条消息内容更新后只有新/变更的表行重建（例如非流式消息追加/编辑后原有表 A 不变、新增表 B），新 hook 闭包持有新 `parsed_tables=[A,B]` 而共享缓存已被清空，新表 B 的 `block_key` 会分配到下标 0 → 表头与全屏灯箱取到表 A 内容。静态多表（无哈希变化）场景已被本轮测试覆盖且正确，此问题仅发生在“hash 变化 + 旧表行复用 + 新表行单独渲染”的增量更新路径。
- **生命周期**：`table_key_caches` 与 `row_restore_focus` 只在 `ThreadSelected`/`RemoteThreadOpened` 时 `retain` 当前线程；同一长线程内行卸载/回收后条目不会移除，长会话有缓慢增长（每个 RowKey 一个 HashMap/闭包）。
- 建议：缓存重置时可保留仍存在的旧绑定，或在 hash 变化后让旧表行也强制重渲染/重新绑定（例如缓存按 `block_key` 存“表格内容签名”校验）；并在行 cleanup/线程清理时移除对应条目。

### P2-10 SourceMap RAF 重同步预算仍可能被未挂载行耗尽
- `annotations.rs:370-386` 与 `mod.rs:201-226`：`sourcemap_resync_attempts` 只在 `source_map.is_some()` 时移除（`:344-348`）；若某行元素在虚拟列表中被构建但 `TextView` 尚未挂载/未提交，4 次 RAF 预算会被耗尽，之后真正挂载时若无其他信号 bump 则高亮可能持续为空直到下一次交互。建议在行卸载/再次进入可见区（或每次 207 重新注册行）重置预算，或提高预算/改为“直到 SourceMap 就绪或行 unmount”的有界退避。

---

## 建议（非阻塞）

- `P2-8` 补一条“流式消息选区 Annotate 返回 false 后 `overlays.annotation_popover_open == false`”测试。
- `P2-9` 补一条“同一条消息 hash 变化后仅新表 hook 被调用”的缓存回归测试（或通过让旧表强制重绑定规避）。
- 长线程会话下监控 `table_key_caches` / `row_restore_focus` 条目数并在行卸载时回收。
