REVIEW 213j 504e2d44ac444832caa578ea78a4ae35a3bfca7e approve_with_notes

# R-213j（Round 1）独立代码审查报告

- **工单**：`213j` — `F-Wave2B` R3 右栏检视器/消息增强/对话流消费端加固闭环（`C02` 211 侧 + `D06`/`D07`/`D08`/`D09`/`D10`/`D11`/`D13`）
- **被审工作树**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213j-wave2b-r3-leaf-domains`
- **被审分支**：`wo/213j-wave2b-r3-leaf-domains`
- **基线 SHA**：`dc8e53eb37b788434373450c5e32d5bf0c40a038`
- **被审精确 HEAD SHA**：`504e2d44ac444832caa578ea78a4ae35a3bfca7e`
- **裁决**：**`approve_with_notes`**（无 P0/P1 硬伤；存在若干非阻塞观察项，见 §五）
- **审查方式**：只读 `git`/`rg`/`rustfmt --edition 2024 --check` + 源码逐行对读；**未运行任何 `cargo`/`rustc`**；引用主监督 S 串行实证（`rustfmt` 10/10 退出码 0、`cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 0 且 0 告警、`cargo test -p workbench-app-nsh --locked` 3/3 轮 **340 passed / 0 failed**）。

---

## 一、白名单与干净度核查（全部通过）

| 检查项 | 结果 | 证据 |
| --- | --- | --- |
| `git diff --name-only dc8e53eb..504e2d44` 严格白名单 | ✅ 通过 | 仅 10 个文件：`features/message_extras/{annotations,mod,preflight,prompt_rail,tests}.rs`、`features/transcript/{stream,tests}.rs`、`features/workspace/{files_library,mod,tests}.rs`，全部落在 `crates/app-nsh/src/features/{workspace,message_extras,transcript}/**`，与并行工单 `213i` 零文件重叠 |
| `git status --short` | ✅ 为空 | 无未跟踪/未提交残留 |
| `git diff --check` | ✅ 无输出 | 无空白/冲突标记问题 |
| `rustfmt --edition 2024 --check`（10/10 文件） | ✅ 全部退出码 0 | 本官独立复跑确认 |
| 提交历史 | ✅ 3 个提交，主题清晰 | `c4ce891 fix(nsh)...` + `f89f157/504e2d4 test(nsh)...`，均为本单闭环内容 |
| 期外豁免边界 | ✅ 未越界 | `C01`/`C02` 父层（`Lagged` 改写 `queued.generation`、跨根不合并去重）/`C03`–`C07`/`D12` 及共享父层（`bridge/`、`store/`、`contracts/`、`features/{cards,commands,composer,auxiliary,sidebar}/**`）**零改动**，正确留给 `213i` |

---

## 二、逐项闭环核查（`C02` + `D06`–`D11`、`D13`）

### 1. `C02`（211 侧）— 检视器代次身份收敛与丢弃终态必可重试 ✅ 闭环

- **`Failed` 监听器（`workspace/mod.rs:2522–2552`）**：
  - 当 `st.generation > 0 && notice.generation > 0` 时严格 `st.generation == notice.generation`，**不再**用 `before_seq == cursor_seq` 兜底；仅当代次绑定未完成（任一侧为 `0`）才回退游标比对。
  - `matches_this || !coord_has_any_inspector_work(coord)` 兜底：即使代次/线程不匹配，协调器已无任何 `LibraryInspector` 槽位（含 `queued/extra_queued` 与 `newer` 侧）时仍清零，防永久卡死。
  - 旧代次迟到 `Failed` 在协调器仍有新代次活跃时**不会**误清新请求的 `library_history_loading`（对应 `R-213h P2-2` / `C02`）。
- **落地页代次失配（`workspace/mod.rs:1721–1739`，`consume_pending_library_inspector_page`）**：
  - 失配分支先查 `coord_has_inspector_older_generation(&coord, &st.target.thread_id, st.generation)`；协调器已无该 `st.generation` 的活跃/待派/排队请求时立即 `clear_library_history_loading()` 再丢弃页面（页面已在入口 `take()` 消费，绝不缓存到新根/新目标）；若仍有同代次在途则保留等待真回包。
  - 迁根失配分支（`st.target != authoritative_target`）同样调用 `clear_library_history_loading()`，保证丢弃终态可重试。
- **派发绑定精确代次（`workspace/files_library.rs:1521–1532`）**：
  - 新增 `coord_find_inspector_older_generation(&coord, &thread_id, before_seq)` 从协调器条目读取**该请求自身**的 generation（而非全局 `inspector_older_generation`），再 `bind_library_history_loading_generation` 绑定；`unwrap_or(coord.inspector_older_generation)` 仅为兜底。
  - 同步拒绝（`!active_in_coord`）路径仍即时清 loading 并返回 `false`。
- **孤儿 loading 自愈守卫（`workspace/files_library.rs:1487–1497`）**：入口检测 `is_library_history_loading()` 且 `coord_has_any_inspector_work == false` 时先清旧锁再正常发起，避免孤儿 loading 卡死单飞锁。
- **辅助函数**（`workspace/mod.rs:90–160`）：`coord_has_any_inspector_work` / `coord_has_inspector_older_generation` / `coord_find_inspector_older_generation` 均纯只读、无 `unwrap`。

### 2. `D08` & `D09`（workspace）— 备份必达回收 + 远端清理严格隔离 ✅ 闭环

- **`D08` 快照结算回收**：
  - `reconcile_failed_pending_reason_for_key`（`mod.rs:696–732`）：`state == None` 时以 `key.is_live_approval(&ui.model.borrow())` 判定，非活跃即 `remove_pending_reason_backup` 永久回收（`should_drop_resolved`），不再仅“既不恢复也不删除”。
  - `restore_failed_pending_reason_backups_inner`（`mod.rs:873–934`）：批量扫描 `None` 锁条目，按 `collect_pending_requests(&model)` 精确比对 `(key, kind == Approval)` 且四元组非空；非活跃即批量回收；`Failed` 条目仍按原逻辑恢复且不覆盖用户新编辑。
  - **有界上限 256**（`MAX_SUBMITTED_PENDING_REASON_BACKUPS`）：`backup_submitted_pending_reason`（`mod.rs:782–855`）满时**先**回收非活跃/已结算项，仍满再按 `submitted_pending_reason_backup_order`（`VecDeque`）最早插入优先淘汰，最后兜底取任一键；所有插入/删除路径均同步维护 order 队列（`remove_pending_reason_backup` / `retain`），无悬挂键。
- **`D09` 远端清理核对 `shared_workspace_id`**：
  - `clear_pending_reason_and_backup_for` 新增 `shared_workspace_id: Option<&str>` 形参（`mod.rs:943–1035`），两处调用点（`InteractionResolved` 传 `None`；`RemoteInteractionResolved` 传从权威模型唯一解析出的 `Some(sw)`）全部更新，全仓无旧签名残留。
  - 显式 `Some(sw)`：草稿（`k.workspace`）与备份（`k.shared_workspace_id`）均按完整四元组严格匹配清理。
  - `None`（事件缺字段）：先由 `active_remote_thread` + `host_state.pending_interactions` 计算唯一 `known_thread_ws` 且需 `!live_ws.contains`，否则退回保守策略 `workspace_should_clear(entry_ws) = !live_remote_workspaces.contains(ws)`——**任何在 `pending_interactions` 中仍存活的另一共享工作区草稿/备份/选中主项都绝不被误删**。
  - `pending_compare.primary` 清理同样按 `resolved_sw` / `live_ws` 过滤（`mod.rs:2823–2833`），不跨空间误清主选。

### 3. `D06` & `D07`（message_extras + transcript）— 旧页 `Failed` 不误杀新活跃请求 + 失败去重同帧老化 ✅ 闭环

- **`D06` 210（`message_extras/preflight.rs:756–830`）**：`notify_preflight_page_error_for_target` 逐条检查等待项 `item.last_requested_cursor` 是否仍满足 `coord.is_page_active_for(Transcript, host_id, thread_id, Older, cursor)`；命中则保留等待项（`kept_for_target = true`），不记 `PageLoadFailed`、不派发 `PreflightRevalidateNotice`；仅当该目标无剩余等待项时才清理 `last_dispatched_*` 单飞标记。
- **`D06` 207（`transcript/stream.rs:2195–2213`，`clear_failed_pagination_for_target`）**：入口以 `coord_has_active_transcript_page(coord, host_id, thread_id, direction)` 判定（本地查 `older/newer_in_flight/pending_dispatch/queued/extra_queued`；远端查 `remote_in_flight_pages/remote_pending_dispatch_pages`）；仍有同目标同方向活跃请求时**整体提前返回**——保留 `pending_older`/`pending_newer`/`pending_until_seq`/`pending_focus_locate`/`active_reveal` 且不弹误导失败 Toast；无活跃请求时才走原清理与 Toast 路径。
- **`D07` 双端（`message_extras/mod.rs:62–80,375–453,660,818–830`；`transcript/stream.rs:109–122,2072–2141,2334`）**：
  - `recent_failed_page_outcomes` 由 `(bool, dir, reason)` 升级为 `RecentFailedPageOutcome { host_id, thread_id, direction, reason, recorded_at }`。
  - 50ms 同帧 TTL：`record_*` / `consume_*` 均先 `retain` 淘汰过期条目；并在**每次进入 `CoreEvent` 观察器入口**调用 `prune_expired_failed_page_outcomes()`，彻底消除跨帧残留误吞后续同文 `CoreEvent::Error`。
  - `consume_failed_page_outcome_for_core_error` 按 `(host_id, thread_id)` 精确匹配（`LoadRemoteTranscriptPage(host/thread)` 解析 `host/thread` 或单 `thread`，本地解析 `thread`，无目标参数时保守通配），命中即消费一次，非同轮/非同目标不再误吞。

### 4. `D10`、`D11`、`D13` — 删除竞态防复活、失效选区联动关浮层、Prompt Rail 补页失败退出 Loading ✅ 闭环

- **`D10`（`message_extras/annotations.rs:181–253`，`commit_popover_annotation_upsert`）**：
  - `pop.annotation_id == Some(existing_id)` 时从权威 `model.draft_annotations_for(target_owner)` 实时查 `live_ann`；**缺失即 `resolved = None`**，绝不再用浮层旧快照重建/复活。
  - 拒绝分支：`close_annotation_popover` 干净关闭浮层 + `ToastTone::Warning` 提示「该批注已被移除，未保存修改；如需添加请重新划选文本」+ `schedule_toast_expiry` + `dirty.toast`，返回 `false`，**0 写入**。`quote_only`（仅加摘录）与「保存批注」共用同一守卫，均已覆盖。
- **`D11`（`message_extras/mod.rs:894–928` + `transcript/stream.rs:704–905`）**：
  - 210 新增 `UiIntent::Custom { domain: "message_extras", action: "close_unpersisted_selection_popover" }`：仅当 `annotation_popover` 存在且 `annotation_id.is_none()`（未保存新选区浮层）并匹配 `popover_matches_unpersisted_close_filter`（`origin|thread|items_csv` 三段过滤，兼容空段）时调用 `close_annotation_popover_without_focus_restore`，同步清空控制器浮层对象与 `overlays.annotation_popover_open`；**已保存批注的编辑浮层（`annotation_id.is_some()`）不受影响**；浮层对象已空但 overlay 标志残留时亦会回收孤儿标志。
  - 207 在 `toggle_turn_process_expanded`（折叠与选区命中任一条件）与 `invalidate_stale_outer_selection` 清理选区时派发该关闭意图（`collect_turn_process_scope_for_state_key` 解析 `thread_id\0turn\0turn_key` 并回填该过程组内全部 item id）；若 210 未注册（单测场景）则保留原 overlay 标志兜底清理。折叠再展开不再重挂幽灵浮层。
- **`D13`（`message_extras/{mod.rs:625–639, prompt_rail.rs:735–850}`）**：
  - `page_outcomes` 的 `Failed` 分支在 `consumer == Transcript && direction == Older` 且协调器无该目标活跃 older 请求时调用 `clear_pending_rail_jump_for_target`（清 `pending_jump_item_id` + `pending_jump_target` 并 `bump_rail()`），异步断连/背压耗尽/错误均立即退出 `LoadingTarget`。
  - `dispatch_prompt_anchor_jump` 在同步派发后检测 `transport_disconnected || shutdown_closing` 且协调器无活跃 older 请求 → 立即清 `LoadingTarget`。
  - `CoreEvent::Error` 观察器新增 `clear_pending_rail_jump_for_core_error` 兜底（本地 `LoadOlderTranscriptPage/LoadTranscriptUntilSeq/SelectThreadAtSeq` 与远端 `LoadRemoteTranscriptPage/OpenRemoteThread`），同样受“协调器无活跃 older”守卫约束，避免误清仍在补页的跳转。

---

## 三、回归测试覆盖核查 ✅ 全部到位且具备真实行为断言

| 要求用例 | 位置 | 核查结论 |
| --- | --- | --- |
| `C02` 211 侧（代次失配/迁根丢弃页自动清零且可立即重试；旧代次 `Failed` 不误清新活跃 loading） | `workspace/tests.rs::wo213j_c02_library_generation_mismatch_late_failed_isolation_and_orphan_self_heal` | 3 段断言：旧代次 `Failed` 不清新 loading；失配 `Landed` 丢弃页面并释放 loading + 立即重试成功；孤儿 loading 自愈。覆盖到位 |
| `D08`（快照结算后备份自动清零 + 256 上限） | `workspace/tests.rs::wo213j_d08_pending_reason_backup_reclaimed_on_snapshot_settlement_and_bounded` | 单键 `pending_reason_draft_for` 回收、批量 `restore_failed_pending_reason_backups` 回收、280 次注入后 `<= 256` 断言。覆盖到位 |
| `D09`（同主机双共享工作区 `ws-1`/`ws-2` 隔离） | `workspace/tests.rs::wo213j_d09_remote_pending_reason_clear_isolates_shared_workspace_id` | 显式 `Some("ws-1")` 清理 + 事件缺字段时仅清 `ws-1`，断言 `ws-2` 草稿/备份/`pending_compare.primary` 全保留。覆盖到位 |
| `D06` + `D07`（210 / 207 双端） | `message_extras/tests.rs::wo213j_d06_and_d07_superseded_failed_keeps_active_preflight_and_dedup_ages_out`；`transcript/tests.rs::wo213j_d06_and_d07_superseded_failed_preserves_new_pagination_and_dedup_ages_out` | 210：被取代游标 `Failed` 保留活跃 preflight 且无过早 revalidate；207：保留 `pending_older`/`pending_focus_locate`/`active_reveal` 且无失败 Toast；双端均验 120ms 过期条目与跨目标条目不再误吞同文 `CoreEvent::Error`。覆盖到位 |
| `D10`（删除后不复活） | `message_extras/tests.rs::wo213j_d10_removed_annotation_not_resurrected_by_stale_edit_popover` | `quote_only ∈ {false,true}` 双循环，断言草稿批注数为 0、浮层关闭、Warning Toast 文案含「已被移除」。覆盖到位 |
| `D11`（折叠/失效选区清 210 浮层对象） | `transcript/tests.rs::wo213j_d11_turn_process_collapse_and_stale_selection_close_unpersisted_popover_only` | 折叠→再展开无幽灵浮层；失效选区关闭；**对照验证已保存批注编辑浮层不受影响**。覆盖到位 |
| `D13`（同步断连 + 异步失败退出 `LoadingTarget`） | `message_extras/tests.rs::wo213j_d13_prompt_rail_exits_loading_on_sync_disconnect_and_async_page_failure` | 无 transport 同步拒绝即刻清 `pending_jump_item_id`；live 传输进入 `LoadingTarget` 后 `fail_all_reads_on_disconnect` 清空并 `rail_rev` 递增。覆盖到位 |

---

## 四、生产代码红线复核 ✅ 全部通过

- **禁用宏/方法扫描**：对 7 个生产文件（`workspace/{mod,files_library}.rs`、`message_extras/{mod,preflight,annotations,prompt_rail}.rs`、`transcript/stream.rs`）全部 `+` 行扫描 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!` / `dbg!` / `println!` / `eprintln!` / `model.borrow_mut()` —— **0 命中**（仅测试文件使用 `expect`/`panic!`，属允许范围）。
- **`RefCell` 重入审查**（逐新增点核对）：
  - `backup_submitted_pending_reason`：`backups` 借用块先结束再调用 `remove_pending_reason_backup`（`borrow_mut`），无重入；`ui.interaction_submission_state` 仅借用 `ui.transient`，与 `ctl` 字段不冲突。
  - `restore_failed_pending_reason_backups_inner`：`backups` 只读借用期间仅访问 `ui.model`（只读）/`ui.transient`（只读），`remove_pending_reason_backup` 在块外执行。
  - `clear_pending_reason_and_backup_for`：`ui.model.borrow()` 限定在内层块内析构；草稿 `retain` 与备份 `retain` 各自语句级临时借用，`order.retain` 在其后。
  - `close_unpersisted_selection_popover` 处理器：`annotation_popover.borrow()` 在独立块内结束；`if` 条件临时借用先于块体析构，块内仅触碰 `ui.overlays`。
  - `toggle_turn_process_expanded` / `invalidate_stale_outer_selection`：`outer_selection.borrow()`、`expanded_turn_processes.borrow_mut()`、`last_projection.borrow()` 均在独立块内析构后再调用 `clear_outer_selection` / 意图派发；`IntentHandlerRegistry::dispatch` 先快照克隆回调再逐个执行（`contracts/ports.rs:924–938`），重入派发安全。
  - `consume_pending_library_inspector_page` / `request_library_older_history`：`page_coordinator.borrow()` 临时借用均限定在语句/块内，未跨越 `dispatch`。
- **UI 字号**：本次未新增任何 UI 文本/样式常量，无 `< 15px` 风险。
- **串行实证引用**：S 已确认 `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 0 且 `workbench-app-nsh` 0 告警；`cargo test -p workbench-app-nsh --locked` 3/3 轮 340 passed / 0 failed。本官未重跑 `cargo`/`rustc`。

---

## 五、非阻塞观察项（Notes，不构成返修要求）

1. **N1（`D06` 守卫粒度偏粗，`transcript/stream.rs:126–161,2203–2212`）**：`coord_has_active_transcript_page` 按 `(consumer, host_id, thread_id, direction)` 判定，不含 `cursor_seq`/`generation`。在极少数“同目标同方向另有一笔不同游标的在途请求 + 本笔 `Failed` 未入协调器即失败”的路径（例如 `enqueue_or_dispatch_remote_page` 的 `shutdown_closing`/`read_isolation` 即时失败分支）会整体吞掉该次失败清理与提示。影响可控：另一笔活跃请求终将给出终态，且 reducer 侧 `ShowToast` 仍独立展示原始错误。建议后续按 `(cursor_seq, generation)` 精化。
2. **N2（`C02` 监听器回退条件略宽于派发要求，`workspace/mod.rs:2536–2540`）**：回退分支触发条件为 `!(st.generation > 0 && notice.generation > 0)`，即 `notice.generation == 0` 且 `st.generation > 0` 时也会走游标比对；而 `bump_generation` 使生产代次恒 `>= 1`，该分支在真实路径不可达，仅为健壮性余量。
3. **N3（`D11` 过滤降级，`message_extras/mod.rs:945–995`）**：`popover_matches_unpersisted_close_filter` 在 `items_csv` 为空时仅按 `origin + thread` 过滤。`collect_turn_process_scope_for_state_key` 在投影缺失/`turn_key` 漂移导致 items 解析为空时会退化为“同会话任意未保存浮层一并关闭”。仅影响未保存新选区浮层，无数据丢失，属可接受的安全侧过闭。
4. **N4（`D09` 保守侧，`workspace/mod.rs:963–1035`）**：事件缺 `shared_workspace_id` 且权威模型在事件到达时仍把该 `(host, thread, interaction)` 列为存活（理论上 reducer 先于观察器更新，实际不会发生），则该次草稿/备份暂不清理，等下一次快照/解析事件收敛。符合审计“事件缺字段时保守核查”的要求，无跨空间误删风险。
5. **N5（`D08` 淘汰策略）**：256 上限全为活跃项时按最早插入淘汰（与派发任务书“优先清理非活跃项或最早插入项”一致）；极端并发下活跃项备份可能被提前淘汰，但对应锁与草稿仍在，仅自动恢复能力退化，可接受。

---

## 六、结论与放行建议

- `213j` 严格落在白名单内，零期外改动，干净度、格式化、生产红线与 `RefCell` 重入审查全部通过。
- `C02`（211 侧）与 `D06`/`D07`/`D08`/`D09`/`D10`/`D11`/`D13` 七项消费端问题均已在生产路径形成闭环，并配有直接驱动真实协调器/意图总线的回归用例；主监督 S 串行编译与 340 项单测 3/3 轮全绿。
- 未发现 P0/P1 硬伤。上述 5 项为非阻塞观察项，可在后续波次顺带收敛。

**最终裁决**：`approve_with_notes`
