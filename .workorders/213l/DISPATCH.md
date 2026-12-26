# 派工任务书：`213l` — `F-Wave2B` R4 消费端（207/210/211）阻塞项与边界全量闭环（`E03` + `F06`/`F07`/`F09`/`F10`）

- **基线与工作树**：切自 `feat/nsh-migration @ 6451bb2058326dff85d5b44e34b67bdcc37eec6c`；专属隔离工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213l-wave2b-r4-leaf-consumers`（分支 `wo/213l-wave2b-r4-leaf-consumers`）。
- **参考审计报告**：务必先完整精读 `D:/WorkSpace/Everything/gpui-harness-workbench/.workorders/F-Wave2B/AUDIT_REPORT_R4.md` §二 `E03` 与 §五 `F06`、`F07`、`F09`、`F10`。
- **严格可写白名单（与并行工单 `213k` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/transcript/**`
  2. `crates/app-nsh/src/features/message_extras/**`
  3. `crates/app-nsh/src/features/workspace/**`
  - **严禁**修改其他任何文件（尤其严禁改 `store/**`、`bridge/**`、`contracts/**`、`crates/core/**`、`features/{cards,commands,composer,auxiliary,sidebar}/**`）！本单必须仅依赖 `6451bb20` 基线已有的 `UiStore` / `PageCoordinatorState` 字段与方法独立通过编译和全部单测！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译和单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check`、`rg`、`git`；严禁调用交互式提问或子代理委派工具；
  - **生产代码零新增禁用调用**：严禁在非 `#[cfg(test)]` 代码中新增 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；UI 字号 `>= 15px`。

---

## 必须 100% 根治闭环的全部条目

### 1. `E03` + `F07`（`features/message_extras/{mod,preflight,prompt_rail,tests}.rs` + `features/transcript/{stream,tests}.rs`）：彻底阻断父层已隔离/确认中的旧分页事件经原始 `CoreEvent` 观察器误伤新等待者，并补齐 `remote_queued_pages` 活跃检查
- **根因**：
  1. 当父层桥接已将迟到旧 `CoreEvent::Error("LoadRemoteTranscriptPage(H/T)")`（或本地旧分页错误）隔离抑制（不发 `PageOutcomeNotice::Failed`，因为新分页仍在背压待派 `remote_pending_dispatch_pages`、单飞排队 `remote_queued_pages` 或在途等待消歧确认读 `remote_in_flight_pages`），`reducer` 末尾仍会触发 `NotifyObservers(CoreEvent::Error)`！
     - 此时 `50ms` 的 `recent_failed_page_outcomes` 没有记录（因为父层故意没发 `Failed`！），导致：
       - `210` 的 `features/message_extras/mod.rs:819–828` 进入 `preflight.rs:937–944, 986–1025`，**完全未检查父层协调器该目标/游标是否仍在活跃/待派/排队**，直接按 `H/T` 排空新等待并打成 `PageLoadFailed`！
       - `210` 的 `prompt_rail.rs:796–848`（`clear_pending_rail_jump_for_core_error`）与 `207` 的 `features/transcript/stream.rs:126–159, 2887–2903` 中的活跃协调检查**漏掉了 `coord.remote_queued_pages`**（`F07`），且未覆盖所有协调中的活跃游标！
  2. 对称地，在迟到成功侧：当父层 `reducer.rs:2933–2941` 收到旧任务的 `CoreEvent::RemoteThreadResynced { reason: OlderHistoryPage { .. }, .. }` 并判定其未覆盖当前在途请求 `P_new`（**未弹出 `P_new`、未发 `PageOutcomeNotice::Landed`**）时，`NotifyObservers(CoreEvent::RemoteThreadResynced)` 仍会送达 `210`（`features/message_extras/mod.rs:748–779`）！`210` 随即用无 token 的 `OlderPageReply` 进入 `preflight.rs:1191–1200, 1271–1317`，在 `P_new` 还没真正返回时就把未推进的游标扣减停滞计数并打成 **`CursorStalled`**！
- **精确修复**：
  1. **补齐完整远端+本地协调活跃判定（闭环 `F07`）**：
     - 在 `207`（`features/transcript/stream.rs`）和 `210`（`features/message_extras/mod.rs` + `prompt_rail.rs`）中，所有检查 `PageCoordinatorState` 是否有某 `(host_id, thread_id, direction)` 的 `PageConsumer::Transcript` 活跃工作的辅助函数，**必须完整覆盖**：
       - 本地：`older_in_flight` / `older_pending_dispatch` / `queued_older_transcript` / `extra_queued_older`（及 `Newer` 对应四槽），**且通过 `coord.is_generation_valid(req.consumer, req.direction, req.generation)` 过滤掉已失效代次**；
       - 远端：`coord.remote_in_flight_pages`、`coord.remote_pending_dispatch_pages` **以及 `coord.remote_queued_pages`**（匹配 `req.consumer == PageConsumer::Transcript && req.host_id.as_deref() == Some(h) && req.thread_id == t && req.direction == dir`）！
  2. **阻断原始 `CoreEvent::Error` 越过父层协调器误杀在途/待派/排队新等待（闭环 `E03` 错误侧）**：
     - 在 `210`（`features/message_extras/mod.rs:819–828` 及 `preflight.rs::notify_preflight_page_error_from_core_error` / `937–1025`）：处理分页 `CoreEvent::Error`（`LoadOlderTranscriptPage` / `LoadTranscriptUntilSeq` / `SelectThreadAtSeq` / `LoadRemoteTranscriptPage` / `OpenRemoteThread`）时：
       - 对于 `LoadOlderTranscriptPage` / `LoadTranscriptUntilSeq` / `LoadRemoteTranscriptPage`：逐个检查等待项的 `last_requested_cursor`（或目标 `(host_id, thread_id)`）——**只要父层 `PageCoordinatorState` 中该等待游标（或该目标的 `Transcript` `Older` 分页槽，含 `in_flight` / `pending_dispatch` / `queued` / `remote_queued_pages`）仍然存活**，说明父层已判定该 `CoreEvent::Error` 属于被隔离的旧任务或正在执行确认读、并未终止当前请求 -> **绝对禁止将该等待项排空或置 `PageLoadFailed`，也禁止提前触发 `PreflightRevalidateNotice`**！（仅当父层协调器中确实已无任何对应的活跃/待派/排队请求、且未被 `recent_failed_page_outcomes` 去重消费时，原始事件兜底才允许清理孤儿等待！）
     - 在 `210` `PromptRail`（`prompt_rail.rs::clear_pending_rail_jump_for_core_error`）和 `207`（`transcript/stream.rs` 处理分页 `CoreEvent::Error` 兜底分支）：同样在父层协调器仍有该目标对应方向（含 `remote_queued_pages`）活跃/待派/排队 `Transcript` 请求时**直接跳过兜底清理**，完全交由权威 `PageOutcomeBus` 终态驱动！
     - 同时在 `207` 的 `PageOutcomeBus` `Failed` 处理（`F07` 精细化）：当收到 `PageOutcomeNotice::Failed` 时，若协调器中已无同目标同方向活跃请求则清理当前等待；若协调器中仍有同目标同方向的**另一游标**后继请求，仅保留与当前仍活跃请求匹配的等待态，绝不掩盖已无协调槽位的真实失败。
  3. **阻断原始 `CoreEvent::RemoteThreadResynced(OlderHistoryPage)` / `OlderTranscriptPageLoaded` 越过父层隔离误扣停滞预算（闭环 `E03` 迟到成功侧）**：
     - 在 `210`（`features/message_extras/mod.rs:748–779` 处理 `CoreEvent::RemoteThreadResynced` 的 `OlderHistoryPage` 分支，以及本地 `OlderTranscriptPageLoaded` 观察器分支）：
       - 任何经由 `PageCoordinatorState` 发起且**当前该等待项请求游标 `cursor` 在 `ui.page_coordinator.borrow()` 中仍然处于活跃/待派/排队态**（`coord.is_page_active_for(PageConsumer::Transcript, host_id, thread_id, PageDirection::Older, cursor)` 为 `true`！）的预检等待项，证明父层 `reducer` **并未认领本次分页事件作为该请求的落地回包**（若是真回包，`reducer` 在调用 `NotifyObservers` 之前早已将其从 `coord` 弹出并准备发 `PageOutcomeNotice::Landed`）！
       - 因此：当对应等待游标仍在 `coord` 中活跃时，原始 `CoreEvent` 观察器**必须跳过对其推送 `OlderPageReply`**（绝不扣减停滞计数、绝不打成 `CursorStalled`），仅在目标消息事实上已进入模型窗口时可做只读命中检查，或统一交由权威 `PageOutcomeNotice::Landed` 驱动重验！

### 2. `F06`（`features/workspace/{mod,files_library,tests}.rs`）：迁根同游标重试跳过已失效旧代次，首笔新根请求直接绑定有效新代次并入新缓存
- **根因**：旧根 `R1` 的 `LibraryInspector` `gen 1` 在途，工作区根迁至 `R2` 后立即同游标再读：父层保留 `gen 1` 在 `older_in_flight` 并将其记入 `coord.invalidated_generations`，同时为 `R2` 分配新代次 `gen 2` 入队；但 `workspace/mod.rs:135–160` 的 `coord_find_inspector_older_generation` 先查 `coord.older_in_flight` 时**漏查了 `coord.is_generation_valid(PageConsumer::LibraryInspector, PageDirection::Older, req.generation)`**，导致错误返回了已作废的 `gen 1` 绑定给 `R2`！随后 `gen 1` 返回发 `Failed(gen 1)` 清掉了 `R2` 的 loading，`gen 2` 真页到达时因无匹配的 `st.generation == 2` 被白白丢弃！
- **精确修复**：
  - 在 `features/workspace/mod.rs` 的 `coord_find_inspector_older_generation`、`coord_has_inspector_older_generation` 与 `coord_has_any_inspector_work` 中：**所有槽位匹配均必须附加 `coord.is_generation_valid(req.consumer, req.direction, req.generation)` 条件**！
  - 且在 `coord_find_inspector_older_generation` 中，当存在多个同 `(thread_id, before_seq)` 有效候选时优先取最大有效 `generation`（即最新为新根 `R2` 分配的 `gen 2`）！
  - 这样：`R1 -> R2` 同游标发起后，`211` 直接精确绑定 `gen 2`；`R1` 旧页返回触发的 `Failed(gen 1)` 因 `1 != 2` 被 `211` 完美忽略（保留 `R2` 的 loading）；紧接着 `R2` 的 `gen 2` 真页返回时 `2 == 2` **第一次就成功合并进 `R2` 的历史文件缓存**！

### 3. `F09`（消费端，`features/workspace/{mod,tests}.rs`）+ `F10`（`features/transcript/stream.rs` + `features/message_extras/{annotations,mod,tests}.rs`）：
- **`F09`（无 `shared_workspace_id` 字段的 `RemoteInteractionResolved` 保守保护）**：
  - 在 `features/workspace/mod.rs::clear_pending_reason_and_backup_for` 中：当事件未携带显式 `shared_workspace_id`（`None`），且 `reducer` 已在观察器运行前把 `host_state.pending_interactions` 中该线程清空（导致 `live_remote_workspaces` 为空）时：
  - 先统计本地 `pending_reason_drafts` + `submitted_pending_reason_backups` 中匹配该 `(Remote, host_id, thread_id, interaction_id)` 的**不同非空 `workspace` 集合 `stored_workspaces`**！
  - 若 `stored_workspaces.len() == 1`（唯一工作区，99.99% 常规情况）：正常清理该唯一工作区的草稿与备份；
  - 若 `stored_workspaces.len() >= 2`（同主机跨共享工作区恰有同 `(thread_id, interaction_id)` 碰撞且事件缺 `shared_workspace_id` 无法消歧）：若 `active_remote_thread` 正在查看其中某一个 `(host_id, sw, thread_id)` 且该视图中 `interaction_id` 已不在 `pending_interactions`，仅清理该活动 `sw`；否则**保守保留不盲目双删**（待后续快照由 `D08` 的 `is_live_approval` 精确回收已结算空间）！
- **`F10`（关闭未保存选区浮层精确绑定选区关联行，不退化误关同会话另一条消息上的新未保存浮层）**：
  - 在 `features/transcript/stream.rs`：
    - 当 `outer_selection` 创建/更新时，除了 `turn_process_state_key`，冻结段 `frozen_spans` 已经持有精确的 `row_key.item_id` 列表！在 `toggle_turn_process_expanded` 折叠过程组或 `invalidate_stale_outer_selection` 清理失效选区时：
      - 若从当前投影未能解析出过程组 `items_csv`，直接从被清理的 `outer_selection` 自身的 `frozen_spans`（或 `anchor.row_key.item_id` / `focus.row_key.item_id`）提取精确关联的 `item_id` 集合传入 `items_csv`！
      - 若既无关联选区被清理、过程组又无法解析出任何 `item_id`（空集），则**不要发送空的 `items_csv` 通配关闭同会话其他行上的未保存浮层**！
  - 在 `features/message_extras/mod.rs::popover_matches_unpersisted_close_filter`：当传入了三段格式 `origin|thread|items_csv` 且 `items_csv` 为空串时，返回 `false`（绝不退化为“通配关闭整个会话所有未保存浮层”！若确实需要关闭全会话浮层，仅在切换会话既有专用路径执行）。

---

## 必须新增的高强度端到端回归单测

1. **`E03` + `F07` 跨模块真实联调测试**（在 `features/message_extras/tests.rs` 新增，**同时真实挂载 `transcript::install` [207] + `composer::install` [208] + `message_extras::install` [210]**，配合真实 `PumpDriver`！）：
   - 远端 `H/T` 旧页排空留下 `abandoned = 1`，随后在 `H/T` 触发带引用预检的补页（以及 `207` 定位补页 + `PromptRail` 跳转补页）：
     - 场景 A（新请求尚在背压 `remote_pending_dispatch_pages` 或单飞队列 `remote_queued_pages`）：送入旧 `CoreEvent::Error("LoadRemoteTranscriptPage(H/T)")` → 断言父层隔离该错误，且 **207 的 `pending_older`/`active_reveal`、210 的预检等待项与 `PromptRail` 的 `LoadingTarget` 全部完好保留（0 次误杀、0 次错误重验）**；
     - 场景 B（新请求已在途 `before_seq=40`，迟到旧成功 `OlderHistoryPage` 返回 `40..49, has_more=true` 未推进游标）：送入该旧 `RemoteThreadResynced` → 断言 **210 绝不扣减停滞计数、绝不进入 `CursorStalled`、208 不提前错误放行或失败**；随后送入真正的新页 `20..39` → 断言 `PageOutcomeNotice::Landed` 驱动 **210 恰好完成重验并由 208 接力恰好 1 次**！
2. **`F06` 真实 `211` 入口迁根同游标测试**（`features/workspace/tests.rs`）：
   - 通过真实 `211` 入口 `request_library_older_history` 在旧根 `R1` 发起 `before_seq=50`（`gen 1` 在途）→ 线程工作区根迁至 `R2` 并再次调用**真实 `request_library_older_history(before_seq=50)`**（绝不手工改绑代次！）→ 断言 `211` 自动跳过失效 `gen 1` 并绑定有效 `gen 2` → 先送入 `R1` 旧页回包（父层判无效发 `Failed(gen 1)`），断言 `R2` 的 `is_library_history_loading()` 保持 `true` 且 `R1` 数据不入 `R2` 缓存 → 再送入 `R2` 新页回包（`Landed(gen 2)`），断言**首笔即成功写入 `R2` 缓存**且 loading 正常清零！
3. **`F09` 真实 `reducer` + `211` 双空间无字段回执测试**（`features/workspace/tests.rs`）：
   - 同一远端主机 `H` 下两个共享工作区 `ws-1`、`ws-2` 存在同 `(thread_id, interaction_id)` 的拒绝理由草稿与备份，当前无活动远端视图 → 经**真实 `PumpDriver` / `reduce`** 送入 `CoreEvent::RemoteInteractionResolved { host_id: H, thread_id, interaction_id }`（模型 `host_state.pending_interactions` 被清空）→ 断言不会盲目把 `ws-1` 和 `ws-2` 两边的草稿/备份同时删光！
4. **`F10` 无关过程组折叠不误关另一消息未保存浮层测试**（`features/transcript/tests.rs` 或 `features/message_extras/tests.rs`）：
   - 在会话消息 `M2` 上划选打开新的未保存批注浮层（`annotation_id == None`），随后折叠同一会话内无法解析子项或无关的过程组 `G1` → 断言 `M2` 上的未保存批注浮层**保持打开不被误关**；而折叠确实包含浮层挂载行 `M1` 的过程组时，未保存浮层被干净关闭！

## 交付检查清单
1. 对本单修改的全部 `.rs` 文件运行 `rustfmt --edition 2024 --check`，确认退出码 `0`；
2. 检查 `git diff --name-only 6451bb2058326dff85d5b44e34b67bdcc37eec6c..HEAD` 严格仅含 `crates/app-nsh/src/features/{transcript,message_extras,workspace}/**`，`git diff --check` 无输出，`git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 提交至 `wo/213l-wave2b-r4-leaf-consumers` 并回报精确 `HEAD SHA`、改动文件清单与逐项闭环证据。
