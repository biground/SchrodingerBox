# 派工任务书：`213n` — `F-Wave2B` R6 最后 4 项 P1 阻塞项（`I01`~`I04`）与同文件边界（`J09`~`J14`）一次性收官闭环

- **基线与工作树**：切自 `feat/nsh-migration @ 5ee841f5934f667ca992554c7dc4676336bdd257`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213n-wave2b-r6-final-closure`（分支 `wo/213n-wave2b-r6-final-closure`）。
- **参考终审报告**：务必先完整精读 `D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/F-Wave2B/AUDIT_REPORT_R6.md` §二（`I01`~`I04`）、§六（`J09`~`J14`）与 §八（放行前最小复验集）。
- **严格可写白名单（共 9 个路径，零越界）**：
  1. `crates/app-nsh/src/store/mod.rs`
  2. `crates/app-nsh/src/bridge/dispatch.rs`
  3. `crates/app-nsh/src/bridge/pump.rs`
  4. `crates/app-nsh/src/bridge/recovery.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/features/cards/tests.rs`
  7. `crates/app-nsh/src/features/commands/mod.rs`
  8. `crates/app-nsh/src/features/commands/tests.rs`
  9. `crates/app-nsh/src/features/message_extras/tests.rs`
  - **严禁**修改其他任何文件（严禁改 `crates/core/**`、`contracts/**`、`bridge/mod.rs`）！保持 6 个受保护结构/枚举（`ActivePageRequest`、`BackpressuredCommand`、`ReadTrackMeta`、`PageConsumer`、`UiIntent`、`PageOutcomeNotice`）零字段/变体增删！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译和单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问或子代理委派工具；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`；所有 `RefCell::borrow()` / `borrow_mut()` 在跨模块通知或回调前必须释放；全部新增/修改的 `PumpDriver` 测试必须显式持有 `LocalPrefsTestGuard`！

---

## 必须 100% 根治的 4 项 P1（`I01`~`I04`）精确设计

### 1. `I01`（`store/mod.rs` + `bridge/reducer.rs` + `bridge/pump.rs` + `features/message_extras/tests.rs`）：写模型前核验远端历史页邻接覆盖并屏蔽跨视图孤立旧页污染连续游标
- **根因（`AUDIT_REPORT_R6.md` §2.1）**：
  1) 旧视图已翻到 `41` 并发出 `before_seq = 41` 后切走（记 `abandoned = 1`）。重开同一 `H/T` 加载尾页 `121..=160`（共 160 条），`207`/`210` 发起 `P1(before_seq = 121)`（预期返回 `81..=120, has_more = true`）。
  2) 旧请求先返回 `1..=40, has_more = false`：Core 在 `remote_view.rs:401-418` 只核 `H/T`，把 `1..=40` 并入 Core 累计表并发出 `RemoteThreadResynced { items: [1..=40, 121..=160], thread: Some(total=160), reason: OlderHistoryPage { has_more: false } }`。
  3) 原 `reducer.rs:2959` **在检查 `PageCoordinatorState` 之前就先把累计 `items` 写入了 `ui.model`**（将 `earliest_loaded_seq` 直接冲成 `1`、`has_older_history` 冲成 `false`！），且 `3050` 行以 `!has_more || earliest_seq < 121` 误判旧页满足 `P1(before=121)`，导致 `210` 对位于缺口 `41..=80` 内的目标 `seq=60` 提前报错 `NoMoreHistory`！且即便随后真 `81..=120` 到达，Core 发出的累计 `items` 仍是 `[1..=40, 81..=120, 121..=160]`，若不屏蔽已隔离的 `1..=40`，`earliest_loaded_seq` 仍为 `1`，`207` 与 `210` 永远无法请求 `before_seq = 81` 去补回中间缺口 `41..=80`！
- **完备代数修复**：
  1. **在 `PageCoordinatorState`（`store/mod.rs`）新增有界孤立远端序号屏蔽表**：
     - `isolated_remote_history_seqs: HashMap<(String, String), BTreeSet<i64>>`（纳入 `prune_remote_aux_maps` 32 目标上限管理，单目标上限 `4096` 个序号；在 `RemoteThreadOpened`、`RemoteThreadClosed`、全量非分页 `RemoteThreadResynced`（`Reconnected` / `Lagged`）、主机移除/吊销、`drain_all_*` 时清除对应 `(host_id, thread_id)` 条目）。
  2. **在 `bridge/reducer.rs` 处理 `CoreEvent::RemoteThreadResynced` 分页回包（`remote_page_meta == Some((dir, has_more))`）时，严格改为「先校验邻接与隔离，通过后再过滤写模型」**：
     - **第一步（只读提取 UI 当前已加载序号集）**：从 `ui.model.borrow().active_remote_thread`（匹配 `host_id` 与 `thread_id`）读取 `ui_existing_seqs: BTreeSet<i64>`（`v.items_by_seq.keys().copied().collect()`）、当前 `prev_total = v.thread.total_transcript_items`；并结合事件携带的 `thread.as_ref().map(|s| s.total_transcript_items)` 计算 `reported_total = prev_total.max(event_total).max(items.len())`。
     - **第二步（与 `isolated_remote_history_seqs` 对齐解封）**：
       - 若当前存在活跃请求 `p_req`（来自 `peek_remote_in_flight` 或 `peek_remote_disambiguating_pending`，且 `p_req.direction == dir`）：
         - 对 `PageDirection::Older`：若 `isolated_set` 中存在 `< p_req.cursor_seq` 的已隔离旧页块，检查其紧邻 `p_req.cursor_seq` 下方的连续段（从 `p_req.cursor_seq - 1` 向下连续存在于 `isolated_set` 中的序号，即 `max_iso_below + 1 == p_req.cursor_seq`）：仅当本次请求游标 `p_req.cursor_seq` **已经推进到紧贴该旧块上界（`max_iso_below + 1 == p_req.cursor_seq`）**时，才将该紧邻旧块从 `isolated_set` 解封释放（使后续真正翻到 `before_seq = 41` 时能正常呈现 `1..=40`）；若仍有缺口（如 `max_iso_below = 40` 而 `p_req.cursor_seq = 121` 或 `81`），保持 `1..=40` 处于屏蔽态！
         - 对 `PageDirection::Newer` 对称：仅当 `min_iso_above == p_req.cursor_seq + 1` 时解封紧邻上方的连续段。
     - **第三步（判定本次回包是否属于跨视图迟到非邻接旧页 / 未推进重复页）**：
       - 令 `candidate_new: Vec<i64>` 为 `items` 中**既不在 `ui_existing_seqs` 也不在当前 `isolated_set`** 的新序号（升序）。
       - 若无匹配同方向的 `p_req`（异向或无活跃槽）：直接判定为**隔离**！将 `candidate_new` 记入 `isolated_remote_history_seqs[(host_id, thread_id)]`，消费 `abandoned` / `twin` 计数，**绝不调用 `apply_remote_thread_resynced_with_meta` 写 `ui.model`**，置 `suppress_isolated_page_observer = true` 并直接结束该事件！
       - 若有同方向 `p_req`：
         - 对 `PageDirection::Older`：取 `below_cursor: Vec<i64> = candidate_new.iter().copied().filter(|&s| s < p_req.cursor_seq).collect()`；
           - **缺口铁证 1（总数守恒矛盾）**：`!has_more`（回包声称已到历史最顶），但 `ui_existing_seqs.len() + below_cursor.len() < reported_total`（例如 `40 (121..160) + 40 (1..40) = 80 < 160`，证明中间必有 `80` 条未加载缺口，`has_more = false` 100% 来自跨过缺口的旧游标 `before_seq = 41`！）→ **非邻接旧页，判定隔离**！
           - **缺口铁证 2（跨视图放弃预算下的游标断层）**：`(has_abandoned || has_twin)` 为真，且 `below_cursor.last().copied().is_some_and(|max_new| max_new + 1 < p_req.cursor_seq)`（例如 `abandoned == 1`，`p_req.cursor_seq == 121`，而新到页最大序号 `max_new == 40`，`40 + 1 < 121` 存在明显断层！）→ **非邻接旧页，判定隔离**！
           - **未推进判定**：`!this_page_satisfies_cursor && (has_abandoned || has_twin || duplicate_noop)`（其中 `this_page_satisfies_cursor` 按过滤屏蔽集后的 `filtered_earliest_seq` 计算：`!has_more || below_cursor.first().is_some_and(|&s| s < p_req.cursor_seq)`）→ **判定隔离**！
         - 对 `PageDirection::Newer` 对称检查总数守恒与 `(has_abandoned || has_twin) && above_cursor.first().copied().is_some_and(|min_new| min_new > p_req.cursor_seq + 1)`。
         - **一旦判定隔离**：将 `candidate_new` 记入 `isolated_remote_history_seqs[(host_id, thread_id)]`，消费 1 次 `abandoned`（或 `twin`）计数，置 `coord.last_page_event_isolated = true` 与 `suppress_isolated_page_observer = true`，**绝不修改 `ui.model`（保留 `earliest_loaded_seq = 121` 与 `has_older_history = true` 原封不动！）、绝不弹出 `p_req`、绝不发 `EmitPageOutcome`**！
     - **第四步（有效页落地时过滤掉仍处缺口之外的 `isolated_set` 序号后再写模型）**：
       - 过滤 `let filtered_items: Vec<SequencedTranscriptItem> = items.into_iter().filter(|it| !isolated_set.contains(&it.item_seq)).collect();`；
       - 用 `filtered_items` 计算 `filtered_earliest_seq` / `filtered_latest_seq` / `filtered_count`（或本页净新增条数），并把 `filtered_items` 传给 `ui.model.borrow_mut().apply_remote_thread_resynced_with_meta(...)`！
       - 注意：当 `filtered_items` 落地后，若 `ui_existing_seqs` 与本次新增合并后仍少于 `reported_total` 且 `isolated_set` 非空（例如 `41..=160` 已齐，而 `1..=40` 仍在 `isolated_set` 待翻页），保持 `v.thread.has_older_history = true`（对 `Older`），确保继续上翻 `before_seq = 41` 时仍可触发请求或解封 `1..=40`！
       - 同时保证 `EmitPageOutcome(Landed)` 与传给 `NotifyObservers` 的 `CoreEvent::RemoteThreadResynced` 中的 `items` **统一使用 `filtered_items`**（使 `210` 的 `consume_landed_older_outcome` 精确命中去重，且没有任何观察器看到缺口外的旧 `1..=40`）！
  3. **必补 `I01` 真实累计集合回归测试**（`features/message_extras/tests.rs`）：
     - 按 `AUDIT_REPORT_R6.md` §2.1 构造 160 条远端会话：先制造 `abandoned = 1`，重开尾页 `121..=160`（`total_items = 160, has_more = true`），挂载真实 `207 + 208 + 210 + PromptRail + PumpDriver`，目标消息/批注/锚点均设在 **`seq = 60`**（位于第二页 `41..=80`！）：
     - 第 1 步：`207`/`210`/`Rail` 发起 `P1(before_seq = 121)`；
     - 第 2 步：先送入旧请求累计回包 `RemoteThreadResynced { items: [1..=40, 121..=160], thread: Some(total=160), reason: OlderHistoryPage { has_more: false } }` → 断言：`P1` **未被结算**、`earliest_loaded_seq` **仍为 `Some(121)`**、`has_older_history` **仍为 `true`**、`210` **未报 `NoMoreHistory`（0 次 `revalidate_notices`）**、`207` 与 `Rail` 保持等待；
     - 第 3 步：送入真 `P1` 累计回包 `RemoteThreadResynced { items: [1..=40, 81..=120, 121..=160], thread: Some(total=160), reason: OlderHistoryPage { has_more: true } }` → 断言：`earliest_loaded_seq` 精确推进为 **`Some(81)`**（而非 `1`！），自动续发 **`P2(before_seq = 81)`**；
     - 第 4 步：送入真 `P2` 累计回包 `RemoteThreadResynced { items: [1..=40, 41..=80(含 seq=60 目标), 81..=120, 121..=160], thread: Some(total=160), reason: OlderHistoryPage { has_more: true } }` → 断言：目标 `seq = 60` 成功定位、`210` 恰好续验 **1 次**、`208` 恰好发送 `SendRemoteAnnotatedPrompt` **1 次**、`207` 与 `PromptRail` 干净收尾！

---

### 2. `I02`（`bridge/recovery.rs` + `bridge/pump.rs` + `bridge/reducer.rs` + `features/cards/tests.rs`）：禁止非空部分委派摘要将未见目标误判为归档缺席，并支持 256 根分块补查
- **根因（`AUDIT_REPORT_R6.md` §2.2）**：
  1) 固定两个委派子线程 `A`、`B`，另有不在首屏的活跃标签 `C`（带待核对本地交互锁）。初读 `HydratePinnedThreads([A, B, C])` 受理后，委派摘要 `[A]` 先到触发 1 次 `[B, C]` 补查并置 `recovery_hydrate_partial_refetched = true`；下一批早已排在订阅队列里的委派摘要 `[B]` 到达，命中 `requested` 且因 `recovery_hydrate_partial_refetched == true`，`recovery.rs:1037-1045` **把尚未见到的活跃 `C` 直接塞入 `last_recovery_hydrate_absent_ids`**，当场删了 `C` 的缓存、持久化标签和交互锁，随后真 `[A, B, C]` / `[B, C]` 反而被 `Idle` `DropStale` 丢弃！
  2) 此外 `Core` 的 `load_active_thread_summaries_by_ids`（`K/store/search.rs:572`）单次最多只查前 `256` 个根 ID（`MAX_PINNED_ROOT_IDS = 256`），超出 256 的未查 ID 绝不能直接判归档！
- **完备代数修复**：
  1. **铁律：任何非空（`!threads.is_empty()`）的部分覆盖回复绝对禁止将未覆盖项塞入 `last_recovery_hydrate_absent_ids`！只有针对未覆盖项查询返回的空集 `threads.is_empty()` 才能证明该批次被查 ID 在 SQLite 中已归档/不存在！**
     - 原理：Core 的单子线程委派摘要 `emit_delegation_summary` 永远只发 `threads.len() == 1` 的非空事件，**绝不可能发出空 `threads: []`**；而当剩余未覆盖目标全为已归档线程时，`HydratePinnedThreads(uncovered_batch)` 在 SQLite `WHERE archived_at_ms IS NULL` 下**必然返回空 `threads: []`**！
  2. **按 `256` 上限分块查询 + 严格递减有界补查（兼顾 `A -> B -> [B, C]` 多委派摘要与 `> 256` ID 边界）**：
     - 在 `RecoveryCoordinator` 定义常量 `pub const MAX_CORE_HYDRATE_ROOT_BATCH: usize = 256;` 与 `pub const MAX_PARTIAL_HYDRATE_REFETCHES: usize = 16;`；
     - 维护：
       - `expected_recovery_hydrate_ids: BTreeSet<String>`（全部尚未被首屏或水合覆盖的目标集合）；
       - `queried_recovery_hydrate_batch: BTreeSet<String>`（当前在途 `HydratePinnedThreads` 命令**实际发往 Core 查询的前 `<= 256` 个 ID**）；
       - `requested_recovery_hydrate_ids: BTreeSet<String>`（当前允许通过 `E04` 零交集过滤的请求集合：初读时为首批 `<= 256` 查询集合与 `expected` 并集，每次补查时更新为新 `queried_recovery_hydrate_batch` 与剩余 `expected` 并集；注意在部分覆盖扣减掉 `A`、`B` 后**从 `requested_recovery_hydrate_ids` 同步移除已覆盖的 `A`、`B`**，从而使重复的第二次 `[A]` 或 `[B]` 直接被 `E04` `DropStale` 拦截，不浪费任何补查次数！）；
       - `accumulated_recovery_absent_ids: Vec<String>`（跨分块累积的、已被 `threads.is_empty()` 确证归档缺席的 ID 列表）；
       - `recovery_hydrate_partial_refetch_count: usize`（部分补查计数）与 `last_recovery_hydrate_unconfirmed_exit: bool`（极端达到 16 次非空子集上限时的保守退出标志）。
     - **当 `on_initial_state_loaded`（及 `pump.rs` 合并 `missing_uncertain_locals` + `mark_initial_page0_covered`）启动 `AwaitingPinnedHydration` 时**：
       - 发送的 `UiCommand::HydratePinnedThreads { thread_ids }` 若超过 `256`，优先把不在首屏的 `expected_recovery_hydrate_ids` 排在前面并截断为前 `256` 项（`batch_ids`），记录 `self.queried_recovery_hydrate_batch = batch_ids.iter().cloned().collect()`！
     - **当 `AwaitingPinnedHydration` 收到通过前置校验的 `PinnedThreadsHydrated { threads }` 时**：
       - **分支 A（`threads.is_empty()`）**：
         - 仅将 **`self.expected_recovery_hydrate_ids` 中属于 `self.queried_recovery_hydrate_batch` 的项**确认为归档缺席：从 `expected_recovery_hydrate_ids` 与 `requested_recovery_hydrate_ids` 移除并推入 `self.accumulated_recovery_absent_ids`！
         - 若此时 `self.expected_recovery_hydrate_ids` **已空**：将 `std::mem::take(&mut self.accumulated_recovery_absent_ids)` 交给 `self.last_recovery_hydrate_absent_ids`，置 `last_recovery_hydrate_partial = false`（干净完成水合阶段）！
         - 若此时 `self.expected_recovery_hydrate_ids` **仍非空**（说明总目标 `> 256`，下一块尚未被查询！）：置 `last_recovery_hydrate_partial = true`，由 `on_pinned_threads_hydrated` 继续发下一块 `<= 256` 的 `HydratePinnedThreads`（**绝不把未查的第 257+ 项误判归档**）！
       - **分支 B（`!threads.is_empty()`）**：
         - 从 `self.expected_recovery_hydrate_ids` **和** `self.requested_recovery_hydrate_ids` 中同步移除本次 `threads` 覆盖的 `t.id`；
         - 若 `self.expected_recovery_hydrate_ids` **已空**：将此前分块累积的 `std::mem::take(&mut self.accumulated_recovery_absent_ids)` 交给 `self.last_recovery_hydrate_absent_ids`，置 `last_recovery_hydrate_partial = false`（全部目标已齐，干净完成水合！）！
         - 若 `self.expected_recovery_hydrate_ids` **仍非空**（例如初读 `{A, B, C}` → `[A]` 剩 `{B, C}` → `[B]` 剩 `{C}`）：
           - 若 `self.recovery_hydrate_partial_refetch_count < MAX_PARTIAL_HYDRATE_REFETCHES`（16 次以内）：
             置 `self.last_recovery_hydrate_partial = true`！`on_pinned_threads_hydrated` 递增 `recovery_hydrate_partial_refetch_count += 1`，取剩余 `expected_recovery_hydrate_ids` 的前 `<= 256` 项构建 `HydratePinnedThreads(next_batch)`，更新 `self.queried_recovery_hydrate_batch` 与 `self.requested_recovery_hydrate_ids = self.expected_recovery_hydrate_ids.clone()`！
             - 随后：若 `C` 仍活跃，无论先到的是原在途 `[A, B, C]` / `[B, C]` 还是新补查 `[C]`，都会命中 `C` 使 `expected` 归零完成（`C` 的缓存、标签、锁 **100% 完好保留**！）；若 `C` 真已归档，`HydratePinnedThreads([C])` 返回 `[]` 走分支 A 确证 `C` 缺席并清理！
           - 若极端情况下 `recovery_hydrate_partial_refetch_count >= MAX_PARTIAL_HYDRATE_REFETCHES`：
             按终审报告 `I02` 规范（“达到上限不能据此证明缺席，证据不足应保留未确认项并明确结束”）：**绝不把剩余 `expected_recovery_hydrate_ids` 放入 `last_recovery_hydrate_absent_ids`**，而是置 `last_recovery_hydrate_unconfirmed_exit = true`（传给 `reducer.rs`：保留未确认线程的缓存、标签和不确定锁，跳过 `tabs.reconcile_with_store` 裁剪与缺席删锁）并结束该阶段！
  3. **必补 `I02` 回归测试**（`features/cards/tests.rs`）：
     - 子场景 A（多委派摘要交错）：固定委派子线程 `A`、`B` + 非首屏活跃标签 `C`（`C` 预置缓存与已受理不确定本地审批锁）→ 初读 `[A, B, C]` 受理 → 第 1 批委派摘要 `[A]` → `[B, C]` 补查受理 → 第 2 批委派摘要 `[B]` → 断言 **`C` 绝未被判缺席（`C` 的缓存、标签、锁全部完好，`AwaitingPinnedHydration` 仍在等待 `C` 并补发 `[C]`）** → 第 3 批真 `[B, C]`（或 `[A, B, C]`）到达 → `C` 正常对账解锁为 `Failed`、标签与缓存保留、进入 `Idle`！
     - 子场景 B（`> 256` 根分块边界）：构造 `257` 个待水合本地 ID（前 256 个已归档返回 `[]`，第 257 个 `thr-257` 为带锁活跃线程）→ 验证首批 `[]` 只清理前 256 个、自动续查第 2 块 `["thr-257"]`，绝不把未查的第 257 个直接判归档！

---

### 3. `I03` + `I04`（`store/mod.rs` + `bridge/{reducer,dispatch}.rs` + `features/cards/tests.rs`）：成对闭合远端慢写 `A` 与递补写 `Q` 的双向终态守恒代数
- **根因（`AUDIT_REPORT_R6.md` §2.3 & §2.4）**：
  - **`I03` 死锁根因**：`A` 的失败在 `Lagged` 中已真丢失，用户手动卡片刷新将 `A` 解锁为 `Failed`（记 `abandoned_lag_remote_write_errors = 1`）并递补 `Q`（`remote_unsettled_write_counts = 1`）。随后 **`Q` 自身在网络上真实失败**，发出唯一一条 `Error("ResolveRemoteInteraction(H/T)")`。原 `store/mod.rs:5324-5347` 消费了 `abandoned` 预算并将 `Q` 标为 `lag_uncertain_remote_keys`，**却未将 `remote_unsettled_write_counts` 减 `1`**！导致 `remote_unsettled_write_counts` 永远卡在 `1`，此后用户即使在 `Q` 卡片上点击手动刷新（`RemoteThreadOpened` 仍含 `Q`），`reconcile_remote_thread_interactions_with_pending` 也因 `remaining_in_flight == 1 > 0` 永远走 `blocked_by_in_flight` 暂缓分支，`Q` 及后续队列永久卡死！
  - **`I04` 误解锁根因**：`A` 已受理、`Q` 排队 → `Lagged` → 自动恢复 `RemoteThreadOpened` 快照只含 `[Q]`（不含 `A`，因为对端已处理 `A`，但本地 `A` 的独立异步 RPC 连接尚未收尾！）。原 `store/mod.rs:5080-5120` 在 `to_clear` 分支清除了 `A` 的锁并递补 `Q`，**却只在 `to_fail` 分支记了 `abandoned_lag_remote_write_errors`，漏掉了 `to_clear` 分支**！随后 `A` 的旧 RPC 连接报读取超时无 ID 错误 `Error("ResolveRemoteInteraction(H/T)")`，直接命中唯一候选 `Q` 将仍在网络执行中的 `Q` 误打成 `Failed`！
- **成对统一守恒状态机（同时 100% 满足 `I03` 与 `I04`）**：
  1. **用精确二元来源枚举替代布尔集合 `lag_uncertain_remote_keys`**：
     - 在 `store/mod.rs` 定义内部枚举：
       ```rust
       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum ProtectedRemoteWriteOrigin {
           /// 该写在 `Lagged` / gap 前已受理，尚未观测到其本地 RPC 任务的终态事件（无论是被快照清锁还是手动解锁，其底层 RPC 仍可能迟到发回 1 次无 ID Error）。
           PreLagUnobservedRpc,
           /// 该写是在 `Lagged` 后新递补受理的写（如 `Q`），期间吸收了 1 次无法区分归属（可能来自旧 `A`，也可能就是 `Q` 自身！）的无 ID Error。
           AbsorbedAmbiguousError,
       }
       ```
     - `TransientPayloads` 中以 `pub protected_remote_writes: HashMap<SharedInteractionKey, ProtectedRemoteWriteOrigin>` 替代（或同步维护）原 `lag_uncertain_remote_keys`：
       - `mark_accepted_interactions_uncertain`（`Lagged`）时：对所有 `host_id.is_some()` 的已受理键写入 `ProtectedRemoteWriteOrigin::PreLagUnobservedRpc`！
  2. **快照对账（`reconcile_remote_thread_interactions_with_pending` + `apply_interaction_reconcile_decisions`）的精确规则**：
     - 在 `reconcile_remote_thread_interactions_with_pending` 中：
       - 若 `!still_pending`（交互已从对端 `pending_interactions` 消失）：一律进 `to_clear` 清锁！
       - 若 `still_pending` 且 `key` 在 `protected_remote_writes` 中（无论是 `PreLagUnobservedRpc` 还是 `AbsorbedAmbiguousError`！）：**自动恢复/非手动快照（`!is_manual_ticket`）绝对不自动解锁**（保持 `InFlight + uncertain`，保护仍在飞行的 `A` 或可能仍在飞行的 `Q`）；**一旦用户主动点击卡片手动刷新（`is_manual_ticket == true` 且 `ticket_ready`）**：
         - 对 `AbsorbedAmbiguousError`（或 `remaining_in_flight == 0`）：**立即允许进入 `to_fail` 解锁为 `Failed`**，绝不被卡住！
     - 在 `apply_interaction_reconcile_decisions` 中处理被移除的键（**同时覆盖 `to_clear` 与 `to_fail` 两个分支！**）：
       - `let origin = tr.protected_remote_writes.remove(&key);`
       - **当且仅当 `origin == Some(ProtectedRemoteWriteOrigin::PreLagUnobservedRpc)` 时**（无论该 `A` 是被 `to_fail` 手动解锁，**还是在 `I04` 中因已从快照消失而被 `to_clear` 清锁**！）：因为我们尚未收到 `A` 本地 RPC worker 的终态事件，给 `tr.abandoned_lag_remote_write_errors[(H, T)]` **`+1`**（上限 16）！
       - **当 `origin == Some(ProtectedRemoteWriteOrigin::AbsorbedAmbiguousError)` 时**（如 `I03` 中手动刷新解锁已吸收过 1 次错误的 `Q`）：**不增加** `abandoned_lag_remote_write_errors`（因为那 1 次错误此前已经到达并被吸收过了！），`Q` 干净解锁为 `Failed` 后，任何排在 `Q` 后面的 `R` 立即递补发出且拥有干净的 `0` 预算！
  3. **当 `CoreEvent::RemoteInteractionResolved` 到达时的精确抵消**：
     - 在 `clear_interaction_submissions_matching` 中：
       - 若命中并移除了仍在 `accepted_interaction_attempts` 中的键（常规完成，包括 `A` 在快照前完成或 `Q` 真实成功）：直接移出 `protected_remote_writes`，**不加** `abandoned_lag_remote_write_errors`；
       - 若本次 `RemoteInteractionResolved(H, T, id)` **未命中任何当前 `accepted_interaction_attempts`**（说明它是此前已被快照 `to_clear` 或手动 `to_fail` 移除的旧 `A` 的迟到成功回执，证明 `A` 的本地 RPC 任务已成功结束、绝不会再发迟到 `Error`！）：将 `tr.abandoned_lag_remote_write_errors[(H, T)]` **`saturating_sub(1)`**（归零则移除键）！
  4. **当 `CoreEvent::Error("ResolveRemoteInteraction(H/T)")` 到达且 `abandoned_lag_remote_write_errors[(H, T)] > 0` 时的精确守恒（核心修复 `I03` + `I04`！）**：
     - 扣减 1 次预算：`*budget -= 1`（归零移除）；
     - **关键修复**：**同步将 `tr.remote_unsettled_write_counts[(H, T)]` 执行 `saturating_sub(1)`（归零移除）**！（因为这 1 次已到达的错误若实际上就是 `Q` 自身的错误，线上已无未决写，`remote_unsettled_write_counts` 绝不能卡在 `1` 阻断后续手动刷新核对！）
     - 对当前 `(H, T)` 的已受理候选（如 `Q`）：保持 `SharedSubmissionState::InFlight`（`unlocked: 0`，**绝不在此时盲目把 `Q` 置 `Failed`**，从而 100% 保护 `I04` 与慢 `A` 场景下仍在飞行的 `Q`！），分配新 `ticket` 写入 `uncertain_accepted_interactions.insert(Q, ticket)`，并置 `tr.protected_remote_writes.entry(Q).or_insert(ProtectedRemoteWriteOrigin::AbsorbedAmbiguousError)`！
     - 验证两条闭环路径：
       - **`I03` 路径（`A` 错误已丢，手动解锁 `A` 递补 `Q`，刚到的错误真是 `Q` 的唯一错误）**：`Q` 此时处于 `InFlight + is_interaction_uncertain(&Q) == true`，`remote_unsettled_write_counts == 0`；用户点击 `Q` 卡片手动刷新（`request_manual_interaction_reconcile(&store, &key_q)`）→ `RemoteThreadOpened` 返回仍含 `Q` → `is_manual_ticket == true && remaining_in_flight == 0` → **`Q` 立即解锁为 `Failed`（可重试），且排在 `Q` 后的后继 `R` 立即递补发出并正常结算，零死锁！**
       - **`I04` 路径（自动恢复快照只含 `[Q]` 清掉 `A` → 记 `abandoned = 1` 并递补 `Q` → `A` 的迟到 RPC 错误到达）**：`abandoned: 1 -> 0` 吸收 `A` 的迟到错误，`Q` 保持 `InFlight`（不被误杀！）；随后保持连接不关通道，分别验证：① `Q` 真成功 `RemoteInteractionResolved(Q)` 到达直接清锁并递补后继；② `Q` 真失败 `Error("ResolveRemoteInteraction(H/T)")` 到达（此时 `abandoned == 0`，唯一候选 `Q`）直接将 `Q` 解锁为 `Failed` 并递补后继！
  5. **必补 `I03` + `I04` 成对端到端回归测试**（`features/cards/tests.rs`，全程保持连接不断流！）：
     - **`I03` 测试**：`A` 受理 + `Q` 串行排队 + `R` 串行排队 → `Lagged` + 自动重开 `[A, Q, R]` → 手动刷新 `A` 解锁 `A` 并递补 `Q` → 仅注入 **1 条** `Q` 的真实 `Error("ResolveRemoteInteraction(H/T)")`（无后续事件，保持连接！）→ 断言 `Q` 进入 `InFlight + uncertain` → 对 `Q` 执行手动刷新 `request_manual_interaction_reconcile(&store, &key_q)` 并喂入 `RemoteThreadOpened([A, Q, R])` → 断言 **`Q` 成功解锁为 `Failed`（可重新提交），且后继 `R` 自动递补发出（+1 发送）并收到 `RemoteInteractionResolved(R)` 正常清锁**！
     - **`I04` 测试**：`A` 受理 + `Q` 串行排队 → `Lagged` + `InitialStateLoaded` + 自动恢复 `RemoteThreadOpened`（**快照只含 `[Q]`，不含 `A`**！）→ 断言 `A` 清锁且 `Q` 自动递补受理 → 注入 `A` 的迟到无 ID `Error("ResolveRemoteInteraction(H/T)")` → 断言 **`Q` 保持 `InFlight` 绝不误解锁** → 分别验证分支 1（`Q` 真成功 `RemoteInteractionResolved(Q)` 清锁）与分支 2（`Q` 真失败第 2 条 `Error` 直接将 `Q` 解锁为 `Failed`）！

---

## 顺手收口同文件 6 项极简 P2（`J09`~`J14`，合计 `< 35` 行）
1. **`J09` + `J10`（`store/mod.rs` + `bridge/dispatch.rs` + `cards/tests.rs` + `commands/tests.rs`）**：
   - 在 `preserve_remote_reconcile_open_ticket`、`record_accepted_remote_reconcile_open`、`defer_remote_reconcile_ticket`、`defer_queued_remote_reconcile_opens_for_target` 合并 `old_t` 与 `new_t` 为 `merged_t = old_t.max(new_t)` 时，**同时 `remove(&old_t)` 和 `remove(&new_t)`**，若任一为真则 `insert(merged_t)`（彻底消除乱序小手动票残留与 `deferred` 路径漏传手动权限）；
   - 在 `request_manual_interaction_reconcile` 中仅对 `key.host_id.is_some()` 远端键登记 `manual_reconcile_tickets`（且若 `dispatch_solicited_interaction_reconcile` 因竞态断连未发出任何受理/排队请求则移除该 ticket）；
   - 在 `commands/tests.rs` 补 1 段直接断言「已受理旧批次 `A`（非 uncertain `ActiveBatch`）成功事件到达时，排队未受理新批次 `B` 的 `last_import_dispatch_receipt` 完好保留」；在 `cards/tests.rs` 补 1 段直接断言「手动刷新票后紧接较新非手动 `skip=0` / `deferred` 票合并后仍保留手动解锁权限」！
2. **`J11`（`store/mod.rs:505-530`）**：`PageCoordinatorState::record_invalidated_generation` 在 `invalidated_generations.len() > 256` 淘汰时，**排除刚刚插入的 `(consumer, direction, generation)` 本身**（优先淘汰同 `(consumer, direction)` 中 `< generation` 的更老项，若本组仅有刚插入这一项则淘汰全局代次最小的旧项），确保新插入的失效代次在满表混合消费者场景下绝不会刚插入就被自己淘汰！
3. **`J12`（`store/mod.rs` + `bridge/reducer.rs` + `cards/tests.rs`）**：当 `CoreEvent::RemoteThreadClosed { host_id, thread_id }` 关闭当前活动远端视图时，若 `ui.latest_selection.borrow().is_none()` 且 `ui.accepted_remote_opens_count(&host_id, &thread_id) > 0`（说明同一 `(host_id, thread_id)` 的重开请求已在途，Core 先发了 `Closed` 紧接着将发 `Opened`），在 `TransientPayloads` 记录 `reopening_active_remote_without_selection: Option<(String, String)>`（任何显式选择切换、主机失效、`RemoteThreadOpened` 或 `Error("OpenRemoteThread")` 时清除），并在 `is_currently_viewing_remote_thread` 中当 `latest_selection == None` 时认领该同目标重开，确保冷启动空 `latest_selection` 下真实 `Closed -> Opened` 序列仍刷新活动视图！在 `cards/tests.rs` 恢复辅助路径补入 `RemoteThreadClosed -> RemoteThreadOpened` 核验。
4. **`J13`（`features/commands/mod.rs` + `commands/tests.rs`）**：`apply_non_settling_late`（约 `536-555` 行）仅当 `imp.importing == true` 时显示 `"已更新先前导入会话状态，当前批次仍在导入中"`；若 `imp.importing == false`（如同批 `[B, A]` 中活跃 `B` 已先正常结算关闭，紧接着处理迟到 `A`），不覆盖 `B` 的完成状态文案！在 `g05` 反序 `[B, A]` 测试中补齐断言。
5. **`J14`（`store/mod.rs:5534-5558`）**：`mark_import_batch_accepted_with_items` 在满 16 项淘汰最早 `marked_uncertain` 候选时，同步将 `tr.ambiguous_import_terminal_credits` 钳制到不超过剩余 `marked_uncertain` 批次数量（`tr.ambiguous_import_terminal_credits = tr.ambiguous_import_terminal_credits.min(remaining_uncertain)`），保持抵扣额度严格守恒！

---

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only 5ee841f5934f667ca992554c7dc4676336bdd257..HEAD` 严格仅含 9 项白名单路径，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213n-wave2b-r6-final-closure` 并回报精确 `HEAD SHA`、改动文件清单与 `I01`~`I04` + `J09`~`J14` 逐项证据。
