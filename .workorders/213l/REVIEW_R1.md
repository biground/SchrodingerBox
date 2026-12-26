REVIEW 213l 580b2afe2c93f25394c6c57ae4b764aebb4b7c02 approve_with_notes

# 独立对抗审查报告 · `R-213l`（Round 1）

- **工单**：`213l` — `F-Wave2B` R4 消费端（207/210/211）阻塞项与边界全量闭环（`E03` + `F06`/`F07`/`F09`/`F10`）
- **被审工作树**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213l-wave2b-r4-leaf-consumers`
- **被审分支**：`wo/213l-wave2b-r4-leaf-consumers`
- **基线 SHA**：`6451bb2058326dff85d5b44e34b67bdcc37eec6c`
- **被审精确 HEAD SHA**：`580b2afe2c93f25394c6c57ae4b764aebb4b7c02`（3 提交：`9686dd8` 修复 + `5e4aded`/`580b2af` 仅测试补强）
- **审查方式**：纯只读（`git` / `rg` / 文件读取）+ `rustfmt --edition 2024 --check`；**未执行任何 `cargo`/`rustc`**，编译与 355 项单测结果直接引用主监督 S 的串行实证。
- **结论**：**0 P0 / 0 P1**，`approve_with_notes`（含 5 条非阻塞 P2 观察项，见 §六）。

---

## 一、白名单、干净度与并行隔离

| 核查项 | 命令/证据 | 结论 |
| --- | --- | --- |
| 改动文件白名单 | `git diff --name-only 6451bb20..580b2afe` 共 9 个文件：`features/message_extras/{mod,preflight,tests}.rs`、`features/transcript/{pagination,stream,tests}.rs`、`features/workspace/{files_library,mod,tests}.rs` | **通过**：100% 落在 `crates/app-nsh/src/features/{transcript,message_extras,workspace}/**`，`grep -vE` 反查 0 行越界 |
| 与并行 `213k` 零重叠 | `213k/DISPATCH.md` 白名单为 `store/mod.rs`、`bridge/{dispatch,pump,recovery,reducer}.rs`、`features/{cards,commands}/**` | **通过**：与 213l 三子树完全不相交；213l 未触碰任何 `store/**`/`bridge/**`/`contracts/**` |
| 工作树状态 | `git status --short` 空；`git diff --check` 无输出；9 文件 `rustfmt --edition 2024 --check` 退出码 `0` | **通过**（本人复验，与 S 记录一致） |
| 生产新增禁用调用 | 对 6 个非测试生产文件的新增行 `grep -E "unwrap\(|expect\(|panic!|todo!|unimplemented!|unreachable!"` | **通过**：0 命中 |
| 字号 | 新增行 `grep -E "px\(|font|size"` | **通过**：本单未新增任何文字尺寸调用（无回归面） |

---

## 二、`E03` + `F07`（`207`/`210`/`PromptRail` 原始事件兜底隔离 + `remote_queued_pages`）

### 2.1 协调活跃判定四槽 + 远端三队列完整性（`F07`）

- `210` 侧 `features/message_extras/mod.rs:80` `coord_has_active_transcript_older` 与 `:135` 新增的 `coord_has_active_transcript_older_cursor`：
  - **远端**：`remote_in_flight_pages` / `remote_pending_dispatch_pages` / **`remote_queued_pages`** 三队列全查（`mod.rs:91–108`、`:143–160`），并叠加 `!invalidated_generations.contains(...)` 过滤；
  - **本地**：`older_in_flight` / `older_pending_dispatch` / `queued_older_transcript` / `extra_queued_older_transcript` 四槽全查，且逐槽 `coord.is_generation_valid(req.consumer, req.direction, req.generation)`（`mod.rs:117–133`、`:168–184`）。
- `207` 侧 `features/transcript/stream.rs:127` `coord_has_active_transcript_page` 与 `:202` `coord_has_active_transcript_cursor`：同样覆盖远端三队列（含 `remote_queued_pages`）与本地 `Older`/`Newer` 各四槽 + `is_generation_valid`（`stream.rs:134–200`、`:209–275`）。
- `PromptRail`：`features/message_extras/prompt_rail.rs` **未改动**，但其两处协调器检查（`:750` 同步断连出口、`:841` `clear_pending_rail_jump_for_core_error`）均直接复用 `super::coord_has_active_transcript_older`，因此随 `mod.rs:80` 的升级**自动获得 `remote_queued_pages` 与本地代次有效性覆盖**，无遗漏分支（`rg page_coordinator prompt_rail.rs` 仅此 2 处）。属**等效闭环**，非漏改。

### 2.2 错误侧：父层已隔离的迟到 `CoreEvent::Error` 不再误杀在途/待派/排队等待

- `210` 原始观察器入口 `mod.rs:885–896` 在 `consume_failed_page_outcome_for_core_error` 未命中（父层故意未发 `PageOutcomeKind::Failed`）时进入 `preflight.rs:860 notify_preflight_page_error`；新守卫 `preflight.rs:1012–1031`：按等待项 `last_requested_cursor` 做**游标级** `coord_has_active_transcript_older_cursor`，并叠加目标级 `coord_has_active_transcript_older`，命中则 `remaining.push(item); continue;`——**不排空、不写 `PageLoadFailed`、不发 `PreflightRevalidateNotice`**。同时 `:1052–1079` 的 `last_dispatched_*` 清理改为 `!drained.is_empty() && !coord_has_active_transcript_older(...)`，避免在保留等待时误清派发归属。
- `207` 原始观察器错误分支 `stream.rs:3155–3210`：新增 `older_guarded_by_coord` / `newer_guarded_by_coord`，对 `pending_older` / `pending_until_seq` / `pending_newer_thread_key` 的清零、以及 `tool-jump:` `active_reveal`（`:3214–3240`）与 `pending_focus_locate`（`:3243–3260`）均加 `!older_guarded_by_coord` 前置。
- `PromptRail`：`prompt_rail.rs:841` 命中活跃即 `return false`，交由权威 `PageOutcomeBus` 终态驱动。

### 2.3 `PageOutcomeBus::Failed` 守卫的游标精确收敛（`F07` 精细化）

- `207`：`stream.rs:2329 clear_failed_pagination_for_target` 以 `pending_older_cursor` / `pending_until_seq_cursor` / `pending_newer_cursor`（新增于 `pagination.rs:105–111` 并在所有清理路径成对置空）逐游标查询 `coord_has_active_transcript_cursor`，仅在**本等待项游标仍活跃**时保留；另一游标占槽时不再掩盖真实失败（`stream.rs:2364–2401`）。`drop(coord)`（`:2403`）在所有 Toast/清理之前释放 `page_coordinator` 借用，无 `RefCell` 重入。
- `210`：`preflight.rs:756 notify_preflight_page_error_for_target` 同样以 `coord_has_active_transcript_older_cursor`（`:772–779`）逐等待项判定保留/失败，替代原 `is_page_active_for` 目标级宽松判断。
- 回归证据：`transcript/tests.rs` `wo213l_f07_remote_queued_pages_and_cursor_precise_failed_guard` 覆盖「cursor 40 在 `remote_queued_pages` 时旧 cursor 50 `Failed` 保留」与「coord 换成 cursor 30 时 cursor 40 真实 `Failed` 必须清空」两侧。

### 2.4 迟到成功侧：原始 `RemoteThreadResynced(OlderHistoryPage)` / `OlderTranscriptPageLoaded` 不再误扣停滞预算

- `210`：`preflight.rs:1227–1252` 对 `outcome_token.is_none()` 的原始 `OlderPageReply`，若等待项游标仍在 `coord` 活跃（无游标时回退目标级），降级为 `PassiveRefresh`（只读驻留检查，**不扣 `pages_loaded`、不推进游标、绝不 latch `CursorStalled`**）；`effective_kind` 同时用于 `:1259` 的 `match` 与 `:1264` 的 B01 去重分支，无遗漏使用点。`:1389–1400` 的 `last_dispatched_*` 清理也加了「无活跃协调请求」条件。
- `207`：`stream.rs:2620–2652` 在 `RemoteThreadResynced` 分支先用 `consume_landed_page_outcome` 判权威 `Landed`，否则以 `coord_has_active_transcript_page(Some(host), thread, dir)` 判 `isolated_late_remote_page`，命中则跳过 `pending_older`/`pending_newer`/`pending_until_seq` 清理（`:2656–2710`），并令 `resume_pending_focus_locate_if_matching(..., false)`（`:2745–2748`）不再把被隔离迟到页当作定位完成。
- 回归证据：`message_extras/tests.rs` `wo213l_e03_and_f07_real_207_208_210_pump_isolated_late_error_and_late_reply`：
  - 真实挂载 **207（`transcript::install`，经 `make_real_dispatch_ctx` → `features::transcript::install`）+ 208（`composer::install`）+ 210（`message_extras::install`）+ 真实 `PumpDriver`**；
  - 通过真实派发 `LoadRemoteTranscriptPage` + `CloseRemoteThread` 自然产出 `abandoned_remote_count == 1`（非手工塞表）；
  - 场景 A1（背压 `remote_pending_dispatch_pages`）与 A2（单飞 `remote_queued_pages` + 合成 `Newer` 占槽）各送一次 `CoreEvent::Error("LoadRemoteTranscriptPage(peer-e03/thr-e03)")` → 断言父层隔离（`abandoned` 0、槽位保留）、207 `pending_older`/`active_reveal`、210 等待项与 `PromptRail.pending_jump_item_id` 全保留、0 次 `PreflightRevalidateNotice`、208 仍处 `AwaitingPage`；
  - 场景 B：在途 `before_seq=40` + 迟到 `OlderHistoryPage` 40..=49 `has_more=true` → 断言父层保留 `P_new`、210 `pages_loaded` 不增、`preflight_budgets` 无 terminal（未 `CursorStalled`）、0 次重验、208 未发送；随后真页 20..=39（含 `tool-25`/`m-25`/`u-25`）→ `Landed` 驱动 210 恰好 1 次重验、207 `pending_older` 归零、`PromptRail` 退出 `LoadingTarget`、208 恰好 1 次 `SendRemoteAnnotatedPrompt`。

**判定**：`E03` 错误侧 + 迟到成功侧、`F07` 三队列与游标精确收敛**均已实质闭环**。

---

## 三、`F06`（`211` 迁根同游标重试代次绑定）

- `features/workspace/mod.rs:90 coord_has_any_inspector_work`：本地 `Older`/`Newer` 四槽（含 `extra_queued_*`）全部改为逐槽 `coord.is_generation_valid(...)`，原 `queued_older_inspector.is_some()` 这类**不校验代次的裸判**已删除。
- `:132 coord_has_inspector_older_generation` 与 `:154 coord_find_inspector_older_generation` 均附加 `is_generation_valid`；后者由「按槽位优先级首个命中」改为**四槽链式过滤后 `.max()`**，同 `(thread_id, cursor_seq)` 存在有效 `gen 2` 与失效 `gen 1` 时精确返回 `2`（`mod.rs:161–176`）。
- `features/workspace/files_library.rs:1487–1504`：`request_library_older_history` 的自愈守卫新增 `loading_target_stale`（`st.target != target_key`），使根迁移后即使反应式同步未触发也能先释放旧 loading 再以真实入口重新派发，并由 `coord_find_inspector_older_generation` 自动绑定 `gen 2`（`files_library.rs:1533–1541`）。
- 下游一致性：`mod.rs:1806–1844 consume_pending_library_inspector_page` 按 `landed_generation` 严格匹配 `st.generation`（`2 == 2` 首笔即 `ingest_inspector_page_for(R2)`）；`mod.rs:2621–2648` 的 `PageOutcomeBus::Failed` 分支 `st.generation(2) != notice.generation(1)` → `matches_this = false`，且 `coord_has_any_inspector_work` 因 `gen 2` 有效而为 `true` → `should_clear = false`，`R1` 的 `Failed(gen 1)` 不会清掉 `R2` loading。
- 回归证据：`workspace/tests.rs` `wo213l_f06_real_library_root_migration_same_cursor_binds_new_gen_and_caches_first_try` 走**真实 `request_library_older_history`**（非手工改绑），经真实 `PumpDriver` 依次送 R1 旧页（断言 `R2` loading 保留、`R2` 缓存为空、promote 出 1 条 R2 命令）与 R2 新页（断言 loading 清零、`inspector_pages_for(target_r2)` 长度 1 且内容为 `m-r2-fresh`、`target_r1` 缓存为空）。

**判定**：`F06` **闭环**。

---

## 四、`F09` / `F10`

### 4.1 `F09`（无 `shared_workspace_id` 的 `RemoteInteractionResolved` 保守保护）

- 新增 `mod.rs:953 stored_remote_workspaces_for`：合并 `pending_reason_drafts`（`k.remote && host/thread/interaction`）与 `submitted_pending_reason_backups`（`host_id/thread_id/interaction_id` + 非空 `shared_workspace_id`）得到**去重工作区集合**。
- `mod.rs:1068–1086` 的 `f09_disambiguated_sw`：仅在 `explicit_sw.is_none() && live_remote_workspaces.is_empty()` 时介入——`len == 1` 正常清该唯一工作区；`len >= 2` 时若 `active_resolved_sw` 命中集合则**只清该活动 `sw`**，否则**提前 `return` 保守保留全部草稿与备份**（不触碰 `submitted_pending_reason_backup_order`，无半清状态）。
- `mod.rs:2908–2930` 观察器同步计算 `ambiguous_multi_ws`（`resolved_sw.is_none() && live_ws.is_empty() && stored_ws_before.len() >= 2`）并屏蔽 `pending_compare.primary` 的误清，与清理侧口径一致。
- 回归证据：`workspace/tests.rs` `wo213l_f09_real_pump_dual_workspace_remote_interaction_resolved_preserves_both_without_active_view` 经**真实 `PumpDriver` / reducer**（`host_state.pending_interactions` 先被父层清空）覆盖三态：双空间无活动视图 → 两边草稿与备份全保留；活动视图 `ws-1` → 仅清 `ws-1`；仅剩 `ws-2` → 唯一工作区正常清理。

### 4.2 `F10`（关闭未保存选区浮层精确关联行）

- `stream.rs:277 format_unpersisted_popover_close_payload`：空 `items` 一律返回 `None`（不再产出 `"origin|thread"` 或 `"origin|thread|"` 通配负载），并把过滤非空项前置。
- `stream.rs:911 toggle_turn_process_expanded`：折叠/展开时同时汇总「被清理选区冻结段中该 `state_key` 的 `row_key.item`」与 `collect_turn_process_scope_for_state_key` 解析出的过程组项；仅当 `format_...` 返回 `Some` 才派发，无法解析出任何 `item_id` 时**不发任何关闭意图**（`:951–961`）。
- `stream.rs:965 invalidate_stale_outer_selection`：由原「只取首个 span 且 items 传 `&[]`」改为遍历 `frozen_spans` 收集精确 `item_id`，为空时回退 `sel.row_key.item`；`close_payload` 为 `None` 时不再执行 `annotation_popover_open = false` 兜底（避免通配关闭）。
- `message_extras/mod.rs:1029 popover_matches_unpersisted_close_filter`：`payload` 为 `None`/空 → `false`；缺失第三段或 `items_csv` 为空 → `false`；未知 `origin_tag` → `false`；末尾要求 `any_non_empty && matched_item`，并新增 `extra_ranges` 的 `target_item_id` 匹配（跨项选区场景）。仅在 `annotation_id.is_none()` 时生效（`mod.rs:980–990`），已保存批注编辑浮层不受影响。
- 全仓反查：`close_unpersisted_selection_popover` 仅 `stream.rs:959/996` 两处派发，均已走 `Some(payload)`；`210` 侧仅此一个消费点，无其它调用方依赖旧通配语义。
- 回归证据：`transcript/tests.rs` `wo213l_f10_unrelated_or_unresolvable_turn_process_collapse_preserves_other_message_unpersisted_popover` 同时挂载 207 + 210，覆盖「折叠无关 G1 保留 M2 浮层」「折叠不可解析 key 保留 M2 浮层」「直接送 `local|t-f10|` 与 `local|t-f10` 均不误关」「折叠含 M1 的 G1 干净关闭 M1 浮层且 `annotation_popover_open == false`」。

**判定**：`F09` / `F10` **闭环**。

---

## 五、红线与联调单测复核

| 维度 | 结论 |
| --- | --- |
| 生产禁用宏/调用 | 6 个非测试生产文件新增行 0 命中 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()` |
| 字号 `>= 15px` | 本单无新增字号调用，无回归风险 |
| `RefCell` 无重入 | 逐新增借用点复核：`preflight.rs:1012–1031`（`page_coordinator` 只读借用与 `pending_preflights` 借用互不相干，块作用域内释放）、`preflight.rs:1236–1252`（临时借用随块结束）、`stream.rs:2340–2403`（`drop(coord)` 早于所有 Toast/清理）、`stream.rs:2640–2652`（临时借用随语句结束）、`workspace/mod.rs:953–996`（`stored_remote_workspaces_for` 顺序借用后释放）均无跨块 `RefMut` 重入 |
| 联调单测真实性 | `E03+F07` 用例真实挂载 207+208+210+`PumpDriver`，`abandoned=1` 由真实派发/关闭自然产生；`F06` 走真实 `request_library_older_history` + 真实 `PumpDriver`；`F09` 经真实 `PumpDriver`/reducer；`F10` 挂载 207+210 走真实 `toggle_turn_process_expanded` 与真实意图派发。**无绕过真实入口的手工重绑或预置模型** |
| 单测新增量 | 5 个新 `#[test]`（`message_extras/tests.rs` 1、`transcript/tests.rs` 2、`workspace/tests.rs` 2）；S 实证 3/3 轮各 355 passed / 0 failed、`cargo check` 0 告警 |

---

## 六、非阻塞 P2 观察项（不阻止放行）

1. **P2-a｜`210` 原始错误兜底的目标级 OR 略宽**（`preflight.rs:1023–1027`）：`coord_has_active_transcript_older(&coord, item_host, &item.thread_id)` 为目标级判断，若协调器里仅剩**另一游标**活跃且该 `CoreEvent::Error` 属于无 `Failed` 回执的真实失败，等待项会被多保留一轮，直到另一游标落地/失败时随 `OlderPageReply`/`Failed` 一并收敛。属「延迟归因」而非悬挂或误杀；如需更紧可仅保留游标级判定。
2. **P2-b｜迟到成功降级仅在游标仍活跃时触发**（`preflight.rs:1236–1244`）：若等待项 `last_requested_cursor` 已不在协调器而协调器仍持有**同目标另一游标**，无 token 的原始 `OlderPageReply` 仍会走权威分支。可达性低（该游标脱离协调器必先经 `Landed`/`Failed`/`ThreadClosed` 结算等待项），建议后续在文档或注释中标注该前提。
3. **P2-c｜远端代次过滤口径与派工文案略有差异**（`message_extras/mod.rs:91–108`、`transcript/stream.rs:134–152`）：远端三队列只做 `!invalidated_generations.contains(...)`，未叠加 `is_generation_valid` 的 `[min_valid, current]` 区间检查（与父层 `is_page_active_for` 一致）。方向上是**更保守**（更少误杀），但若 213k 后续在 `Lagged` 后抬高 `min_valid_generation`，旧远端槽仍会被视为「活跃」而多保留等待；建议合入 213k 后复核。
4. **P2-d｜`invalidate_stale_outer_selection` 在选区无法解析出任何 `item_id` 时不发关闭意图**（`stream.rs:965–1005`）：行为已从「可能误关」转为「可能残留未保存浮层」。符合 F10「宁漏不误」的取舍，但若选区本身无 `row_key.item`（如跨行空项选区）会留下一个需用户手动关闭的浮层，建议后续在选区创建路径保证 `frozen_spans` 必含非空 `item_id`。
5. **P2-e｜`prompt_rail.rs` 未在本单 diff 中**：其协调器守卫通过 `message_extras::coord_has_active_transcript_older` 间接升级（已核两处调用点），行为闭环；仅提示后续若有人在 `prompt_rail.rs` 内联 `page_coordinator` 判断，会绕过 `remote_queued_pages` 覆盖。

---

## 七、最终裁决

`REVIEW 213l 580b2afe2c93f25394c6c57ae4b764aebb4b7c02 approve_with_notes`

- **P0**：0
- **P1**：0
- **P2**：5（全部非阻塞观察项，见 §六）
- `E03`、`F06`、`F07`、`F09`、`F10` 五条要求均已实质闭环，且具备真实 207/208/210/`PumpDriver`/211 入口级回归测试；白名单严格、与 `213k` 零重叠、红线 0 违规。建议按计划进入 S 的串行合入验收。
