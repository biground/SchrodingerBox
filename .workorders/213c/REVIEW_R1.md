Verdict: request_changes | P0: 0 / P1: 1 / P2: 3

# WO-213c · 独立代码审查 R1（F-Wave2B 工作区右栏与 Diff 预检全量闭环）

审查对象：`DISPATCH.md`（`213c`）全部 7 文件改动，比较区间 `7b83f4245ba6be6f30427781d04d637ed8e384c3..5809c2d94db4db3539edcf97458ea57e9a7a5aea`（分支 `wo/213c-wave2b-workspace-closure`，HEAD `5809c2d94db4db3539edcf97458ea57e9a7a5aea`，+3087 / −534）。

## 1. 审查边界与独立证据

- 本轮**未运行 `cargo` / `rustc`**；未修改任何业务源码；唯一写入为本报告 `.workorders/213c/REVIEW_R1.md`。
- 已逐文件读取完整 diff 与相关调用方/被调用方生产源码（含 `bridge/dispatch.rs`、`bridge/reducer.rs`、`store/mod.rs`、`features/composer/{preflight,queue,dock,mod}.rs`、`features/cards/{approval,mod}.rs`、`features/transcript/watch_notice.rs`、`contracts/ports.rs`、`platform_open.rs`）。
- 独立执行的只读命令：`git diff --name-only` / `git diff --check`（无输出）/ `git status --short`（为空）。编译、`rustfmt --edition 2024 --check`、`cargo test` 3×274 passed 结论引用主监督 S 的串行实证，本轮未重跑。
- **白名单核查通过**：7 个文件全部严格落在 `crates/app-nsh/src/features/workspace/**`（6 个）与 `crates/app-nsh/src/platform_open.rs`（1 个），无越界。
- **生产代码禁用调用核查通过**：6 个生产文件未检出 `.unwrap()` / `.expect(…)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；`platform_open.rs` 检出的 3 处均在既有 `#[cfg(test)] mod tests` 内，且不在本区间 diff 中。

## 2. 逐项闭环核对

| 项 | 结论 | 证据与备注 |
| --- | --- | --- |
| **P1-01** 队列项冷缓存异步 Diff 预检缓存并续验 | ❌ **端到端未闭环（P1-1）** | `diff_preflight.rs:753-768,1149-1240` 已把 `in_flight` / `latest_version_by_draft` 升为 `PreflightTrackKey{draft_key, queue_item_id}`、缓存键升为 `(draft_key, draft_version, fingerprint)`，队列项分支正确地不再比对实时草稿（`1088-1106`），`invalidate_draft` 保留队列 track（`760-768`），bridge 二次预检能命中缓存（`1481-1510`）。**但真实 208 出队路径从未注册 `PreflightRequestContext`**：唯一登记点是 `bridge/dispatch.rs:3634-3642`（`handle_submit_draft`），而冷缓存 `Loading` 由 `features/composer/preflight.rs:117-128` 先产生且不登记上下文；该 request 的 `request_id` 查不到 ctx，`queue_item_id` 恒为 `None`，完成时走实时草稿分支（`1107-1122`），入队清空后版本/指纹不符被静默丢弃，既不写缓存也不发通知。详见 P1-1。 |
| **P1-06** 精准消费 Watch 审批四元组 | ✅ 闭环 | `review_pending.rs:113-188` 同时支持 `InspectApprovalPayload::decode`（JSON）与旧 `cards / inspect_approval` 的 `host\|workspace\|thread\|interaction` 兜底；`find_pending_request_by_quad` 按 `(host, workspace, thread, interaction)` 精确匹配（远端优先、`host_id: None`/本机 host 回退本地；跨本地/远端与跨宿主同名交互不串）；`mod.rs:608-636` 强设 `pending_compare.primary`，未命中时 `clear_selected_pending` + Warning Toast「该审批已处理或已失效」；`mod.rs:1937-1955` 消费 `workspace` 与 `cards` 两种域；Decode 失败分支同样清空旧选中并提示。207 当前仍发 `cards/inspect_approval` 管道串（`watch_notice.rs:776-783`），已由兜底路径覆盖。 |
| **P1-07** 统一共享审批防重锁 | ✅ 闭环 | 已删除 `pending_submitting` / `begin_pending_submit` / `finish_local_pending_submit`（全仓无残留引用）；`review_pending.rs:95-102,192-320` 以 `PendingTarget::to_shared_interaction_key` 映射到 `UiStore::shared_interaction_submissions`，与 `209` 的 `cards/approval.rs:104-112`、`CardTargetContext::local/remote`（`ports.rs:966-986`）逐字段一致（本地 `host_id/shared_workspace_id` 均为 `None`，远端均为 `Some`）；`try_submit_pending_approval` 先查 `is_interaction_submitting`，派发后按 `bridge/dispatch.rs:3172-3216` 回执（Accepted / QueuedBackpressure / Rejected / Disconnected）处理，不在派发后立即清锁；锁由 `dispatch`/`reducer`/`cards` 在失败、断连、背压耗尽、解决回执时释放；`review_pending.rs:791-810,1329-1440` 在 `InFlight` 时禁用拒绝按钮且隐藏批准按钮，`Failed(msg)` 显示「可重试」；不同交互互不影响。 |
| **P1-08** 异步任务稳定 Owner + 取消/失败清等待态 | ✅ 主体闭环 | `shell.rs:32-35` 与 `mod.rs:122,414-427` 绑定 `store.app_owner` 为稳定 `task_owner`，三处异步入口（HTML `mod.rs:1395-1490`、Git `mod.rs:874-922`、Diff 预检 `diff_preflight.rs:1570-1634`）全部改挂稳定 Owner，无任何残留裸 `spawn`（`rg "\bspawn\("` 仅稳定 Owner 包装 + 子进程 spawn）；`GitRefreshGuard`、`HtmlDetailLoadGuard`、`DiffPreflightInFlightGuard` 在 Drop 时清零 `git_refreshing_scope` / `html_detail_state.loading` / `in_flight` 并 `bump_local`；`blocking` `Err` 分支均有终态（Git 写可恢复错误快照、HTML 清 loading 写中断提示、Diff `fail_async_verification_for` 清 `in_flight` 并写失败结果/发续验通知）；`req_gen`/`scope`/`git_epoch`/`html_detail_gen`/`LibraryTargetKey` 代次校验保留。*观察（不计 P2）*：三个 Guard 均构造于 async 块体内，若任务在首次 poll 前随 Owner 销毁被直接丢弃则不会执行 Drop（仅发生在 `app_owner` 销毁/退出阶段）。 |
| **P1-09** Git 刷新回写保护 | ✅ 闭环 | `mod.rs:832-870` 启动前记录 `started_draft_version` 与每条批注 `(id, source_start, source_end, quote, anchor)`；`apply_diff_annotation_checks`（`mod.rs:946-1008`）逐条重读实时 `draft_payload_for`：找不到 `ann.id`（删除/入队清空）→ 丢弃并清状态，不复活；`matches_live_anchor` 比对全部锚点字段（thread/root/path/base/group/old/number/original）与区间/quote（不比对 `note`、`stale`），重绑后不匹配 → 丢弃；备注被改但锚点未变 → 以实时 `live_ann` 为底本仅 `mark_stale`，派发 `UpsertAnnotation` 携带 `expected_version: Some(live_version)`，不再用启动前旧克隆覆盖。循环内每次重新读取实时版本，多条批注连续写回不会因版本递增互相覆盖。 |
| **P1-10** Library 完整目标键隔离 | ✅ 闭环 | `files_library.rs:44-123` 定义 `LibraryTargetKey{is_remote, host_id, workspace_scope, thread_id}`，本地 `workspace_scope` 用规范化（去 verbatim、`/`、Windows 小写）的 worktree/工作区路径或 ID，远端用 `(host_id, shared_workspace_id, thread_id)`；`mod.rs:1179-1245` `inspector_pages` 改为 `BTreeMap<LibraryTargetKey, Vec<TranscriptPage>>`，`inspector_pages_for`/`earliest_inspector_seq_for`/`is_library_history_loading_for` 严格按完整键读取，远端一律返回空/`None`；`files_library.rs:1461-1507` 远端不发起也未命中本地检视器；`files_library.rs:1550-1605` 远端强制 `pages = Vec::new()`，且 HTML 详情仅在 `!is_remote && html_detail_target_scope == active_target_key && active_target_key.is_some()` 时渲染；`mod.rs:1260-1510` HTML 状态/异步任务全程携带 `active_target`（`html_detail_target_scope`），迟到回写校验 `html_detail_gen` 且 `live_target == expected_target && target_scope == expected_target`，远端打开直接拒绝并提示；`sync_on_active_thread_change` 用完整目标键进行失效。同名 thread_id 的本地↔远端、远端宿主 A↔B 零复用、零泄漏。 |
| **P1-12** 8 个 `workspace-211:*` 命令 + 文件预览可执行 | ✅ 闭环（本工单范围） | `mod.rs:1781-1873` 抽出 `execute_workspace_command` 覆盖 8 个命令（pending/diff/git/library/tree/context/background/toggle 开关）与 `preview_artifact`/`open_file_preview`（本地走 `open_local_file_preview` 选中并加载预览、远端走 `open_remote_file`，随后打开 `Files(WorkspaceTree)`）；`mod.rs:2349-2361` 全部 8 项以 `register_with_handler` 登记（`ports.rs:714-732` 同步登记 spec + executor）；`mod.rs:1960-1971` intent handler 兼容 `workspace-211`、`workspace` 与 `palette` 域 `workspace-211:*` 兜底；`commands/palette.rs:1609-1621` 先 `palette_commands.execute` 再回退 Custom，`palette.rs:1688-1695` 文件行发 `workspace / preview_artifact` + 路径。其余 8 个跨域注册项（`sidebar.*` 5 + `aux.*` 3）不在本工单白名单，需由 `213d/213e` 闭环。 |
| **P2-03** 仅按自身检视器分页事件清理 Library loading | ✅ 闭环 | `mod.rs:2203-2263`：`OlderTranscriptPageLoaded/NewerTranscriptPageLoaded` 只消费 `ui.transient.library_inspector_page`（`reducer.rs:717,852` 仅对 `PageConsumer::LibraryInspector` 写入），主流分页事件（`None`）不再误清 loading；`CoreEvent::Error` 分支仅当 `page_coordinator` 中已无任何 `LibraryInspector` 的 in-flight/pending/queued 请求时才清 loading，主流失败不会清 Library，检视器自身失败可正常解除等待。 |
| **P2-05** 移除直接 `model.borrow_mut().mark_thread_changes_read` | ✅ 闭环（含残留观察） | `mod.rs:648-682` 只读检查后派发 `UiIntent::DispatchCore(Box::new(UiCommand::MarkChangesRead))`；`bridge/dispatch.rs:3581-3603`（213b）在唯一写入路径执行乐观标记 + `dirty.workspace/sidebar`，断连时回退 `has_unread_changes`。`rg "model\.borrow_mut\(\)"` 在 workspace 生产代码中为 0。*观察（不计 P2）*：控制器本地 `marked_changes_read_threads`（`mod.rs:639-644`）在断连回退后不会回收，仅在 `TurnChangesUpdated` 清空，断连期间不会自动重试标记（`has_unread_changes` 与后端一致，但 UI 去重集停留在已尝试状态）。 |
| **P2-07** HTML 路径/元数据/指纹 I/O 下沉后台 | ✅ 闭环（含新增 P2-2） | `files_library.rs:509-532` 仅保留纯内存词法预检 `precheck_html_preview_input_syntax`（空路径、NUL、相对路径越界/缺根）；`resolve_html_preview_with_fingerprint_blocking`（`535-568`）与 `platform_open.rs:587-603` `canonicalize_regular_file_with_fingerprint_blocking` 在 `blocking` 闭包内完成 canonicalize、普通文件校验、指纹与受信任根边界；`mod.rs:1395-1490` 异步路径不再在 UI 线程做任何文件系统访问，`retry_html_snapshot` 复用同一路径；`file_cache_fingerprint` 仅被后台辅助 `load_or_capture_html_snapshot_blocking` 调用。遗留：Diff 预检根校验新增 UI 线程同步 `canonicalize`（见 P2-2）。 |
| **P2-08** 可信根重绑定 + epoch 竞态不卡死 | ⚠️ 竞态闭环，根校验偏宽（P2-1） | `diff_preflight.rs:883-913` 将锚点 `root` 与 `resolve_trusted_worktree_roots`（worktree/工作区规范化根）比对，不匹配返回 `Blocked` 并提示重绑/移除；`review_before_submit` 与 `finish_pending_with_verifier` 均走该入口；`complete_async_verification_for`（`1159-1185`）在 `git_epoch` 前进时拒绝写缓存/解锁，且若等待请求仍有效则发出 `PreflightRevalidateNotice`，`fail_async_verification_for` 对 `blocking` 失败给出终态，不再卡死；测试覆盖 sibling 旧 root 拒绝与 epoch 竞态续验。根校验方向/空集问题见 P2-1。 |

## 3. 阻断项（P1）

### P1-1 · P2/P1-01 生产队列出队路径仍静默丢弃异步 Diff 预检（端到端未闭环）

**现象与影响。** 冷缓存下，带 Diff 批注的队列项出队时仍无法写入缓存、无法发出 `PreflightRevalidateNotice`，208 快照永远停在 `Loading`。这正是终审 `AUDIT_REPORT_R1.md` P1-01 的原始阻塞场景，本轮只在其上叠了一层“有上下文时正确”的分支，真实链路仍命中原缺陷。

**证据链（静态可复现）。**

1. 队列入队：`features/composer/dock.rs:534-538` 发 `UiIntent::QueueDraft`；`features/composer/mod.rs:468-471` 由 208 拦截入队并清空实时草稿（`ClearIfVersionMatches`），不经过 bridge `handle_submit_draft`，不产生 `PreflightRequestContext`。
2. 出队/立即发：`features/composer/queue.rs:449,513,818` 调 `submit_with_preflight(_auto_dequeue)` → `features/composer/preflight.rs:117-128` 自取 `request_id = ui.next_reveal_request_id()` 并直接调 `reviewer.review_before_submit(ui, &req)`，**全程未调用 `store.register_preflight_context`**。
3. 唯一登记点：全仓 `rg "register_preflight_context"` 仅 `bridge/dispatch.rs:3634-3642`（`handle_submit_draft`，仅在 208 返回 `Ready` 后由 `dispatch_send_draft_checked` 触发）；`store/mod.rs:1945-1952` 的 `preflight_context(id)` 只查该表，无任何回退。208 侧的 `PendingSubmitSnapshot` / `PendingPreflightReview` 不进入该表。
4. 因此 `diff_preflight.rs:1486-1489` 的 `ui.preflight_context(request.request_id).and_then(|c| c.queue_item_id)` 对 208 请求恒为 `None`；`1573-1580` 以 `PreflightTrackKey{draft_key, queue_item_id: None}` 记为“实时草稿 track”并 spawn。
5. 完成时 `resolve_queue_item_id_for_completion`（`1069-1086`）先查 ctx（无），再查 `in_flight`（该 track 记录的 `queue_item_id` 就是 `None`）→ 仍为 `None`；`request_still_matches_live_or_queue` 走实时分支（`1107-1122`），而实时草稿在入队时已被清空并递增版本，`live_payload.version != draft_version` 且指纹不符 → 返回 `false`；`complete_async_verification_for` 只做 `remove_matching_in_flight` 后返回，**缓存不写、通知不发**。
6. 新增单测 `features/workspace/tests.rs:2280-2293` 是**手工** `register_preflight_context(... queue_item_id: Some("queue-item-1") ...)` 后再调 `review_before_submit` / `finish_pending_with_verifier`；它验证了协调器在“上下文已存在”时的逻辑，却掩盖了生产链路中 208 从不登记上下文这一事实。

**修复方向（需 S 协调，208 不在 213c 白名单）。** 任选其一：① 208 在 `submit_with_preflight_inner` / `handle_preflight_revalidate_notice` 为自身 `request_id` 登记 `PreflightRequestContext`（携带 `queue_item_id = source_queue_id` 或等价队列身份，并在 Ready/终态回收）；② 由 213b/208 扩展 `PreflightReviewRequest` 或新增 port 传递不可变队列身份；③ 若只允许 213c 改动，则 211 侧无法区分无上下文请求是实时还是队列（`draft_key`/模型均无可靠标记），必须在派工书层面先补齐 208/契约侧能力。修复后需补一条走真实 `submit_with_preflight`（非手工登记）的用例：入队清空 → 出队 Loading → 异步完成 → 断言缓存写入 + 通知 + 二次预检 Ready。

## 4. 观察与整改项（P2）

### P2-1 · `P2-08` 可信根校验过宽：允许任意祖先目录且空根集直接放行

- `diff_preflight.rs:582-590,622-637`：`normalized_path_is_ancestor_or_eq(&norm_anchor, &norm_trusted)` 允许锚点编码的 `root` 是可信根的**任意祖先**（包括 `D:/`、`C:/` 这类驱动器根或父仓库根）。例如可信根 `D:/repo` 时锚点 root `D:/` 会通过（`"D:/repo".strip_prefix("D:") == "/repo"`），随后 `evaluate_anchors` 会在该祖先目录执行 `git_base`/`git_patch` 与读文件，与“核对锚点编码 root 与当前可信根”的本意不符。
- 线程从工作区迁移/绑定到 worktree 后，`resolve_trusted_worktree_roots`（`592-620`）同时接纳 `wt.path` 与工作区 `ws.path`；若锚点记录的是迁移前的工作区 root，它与可信列表中的 `ws.path` 精确相等，仍被放行并检查旧目录——这正是 P2-08 要求拒绝的场景。单测 `tests.rs:3220-3240` 只用了兄弟目录 `ws-old`，未覆盖祖先目录与工作区→worktree 迁移。
- `anchor_root_matches_trusted_roots:623-625` 在 `trusted_roots.is_empty()`（线程未在工作区/存档视图找到、或工作区 path 为空）时直接返回 `true`，等于跳过根校验。
- **建议**：只做规范化相等（或仅允许**可信根是锚点 root 的祖先**以外的明确子目录白名单），迁移时以当前生效 root（worktree 优先）为唯一权威，不接受旧工作区 root；空可信根集改为 fail-closed（`Blocked`/`StaleLocked` 要求先绑定工作区），并补祖先 root、worktree 迁移、空根集三组用例。

### P2-2 · `P2-07` 目标下新增 UI 线程同步 `std::fs::canonicalize`（send/preflight 热路径）

- `diff_preflight.rs:564-580` 的 `normalize_root_for_compare` 对锚点 root 与每个可信根做同步 `std::fs::canonicalize`，它经 `validate_structural_with_store`（`883-913`）在 `review_before_submit` 中执行；该函数运行于 UI 线程（208 `submit_with_preflight` 与 bridge `handle_submit_draft` 都是同步派发）。
- 一次发送/续验会对每个批注与每个可信根重复触发磁盘/网络挂载 I/O，与 P2-07“路径规范化下沉后台 blocking”的方向相反；慢盘或网络挂载上会阻塞点击/发送与回执处理。
- **建议**：把根规范化结果缓存到 controller/coordinator（按 scope + root 失效），或把 root 校验移入 `blocking`/异步任务内并在完成回写时复核；至少避免在 UI 线程对同一路径重复 `canonicalize`。

### P2-3 · 拒绝理由草稿在派发前即被取出，失败重试静默丢失用户输入

- `review_pending.rs:200-206` 先 `ctl.take_pending_reason_note_for(key)`，再 `cx.dispatch(ResolveApproval)`。新增的失败分支（`Rejected`/`Disconnected` 及背压耗尽 `immediate_failure`，`241-290`）会提示「上次提交未送达…（可重试）」并保留按钮可重试，但此时 `pending_reason_drafts` 中该目标的理由已被移除，重试会把 `note: None` 发给后端，用户此前填写的拒绝理由无提示丢失（对比新 UI 文案暗示完整重试）。
- **建议**：失败路径将 `note` 写回 `pending_reason_drafts`（或仅在确认 Accepted/QueuedBackpressure 后再消费草稿），并补一条「填写理由 → 断连失败 → 重试仍携带该理由」的用例。

## 5. 红线与测试核查

| 检查项 | 结论 |
| --- | --- |
| 白名单（`features/workspace/**` + `platform_open.rs`） | 通过：7 文件严格落在白名单内，`git status --short` 干净，`git diff --check` 无输出。 |
| 生产代码零 `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unimplemented!`/`unreachable!()` | 通过（`platform_open.rs` 仅既有 `#[cfg(test)]` 模块内有 `unwrap`/`expect`，未在本区间改动）。 |
| NSH Owner 稳定生命周期（P1-08） | 通过：三处异步任务均挂 `store.app_owner`，Drop guard 覆盖成功/失败/取消，代次核验保留；仅 Guard 构造位于 async 块内这一退出期边界（见第 2 节观察）。 |
| 等待态不卡死 | 部分通过：Git/HTML/Diff 失败与 epoch 竞态均有终态/续验通知；**但 P1-01 队列出队真实链路仍会永久停在 `Loading`（P1-1）**。 |
| 旧回写不覆盖新编辑（P1-09） | 通过：删除/重绑/入队清空丢弃、仅改备注以实时 `live_ann` 为底本并带 `expected_version`。 |
| 本地/远端零串扰（P1-10、P2-03） | 通过：`LibraryTargetKey` 全键索引 + 远端强制空页集 + HTML 目标作用域门控 + 迟到任务 `live_target` 复核；主流分页事件不再误清 Library loading。 |
| 根路径不可绕过（P2-08） | 部分通过：见 P2-1（祖先 root 可通过、空根集跳过、worktree 迁移旧 root 仍被接纳）。 |
| 测试覆盖 | 新增 8 组回归测试（`tests.rs` +1200 行）覆盖 P1-01/06/07/08/09/10/12、P2-03/05/07/08 的协调器/控制器层行为；但 P1-01 用例手工注入上下文、P1-08 用例直接构造 Guard（未走真实 NSH 重绘取消时序）、P2-08 未覆盖祖先 root 与 worktree 迁移，测试通过与生产闭环存在缺口。 |

## 6. 结论

**`request_changes`（P0: 0 / P1: 1 / P2: 3）。** 213c 对 `P1-06/07/08/09/10/12`、`P2-03/05/07` 的 211 侧实现总体扎实，白名单、格式与生产安全调用合规；但 **P1-01 在生产队列出队链路上仍会静默丢弃异步 Diff 预检并让 208 永久等待**（213c 侧判定逻辑正确，缺口在于 208 从未为自身预检请求登记 `PreflightRequestContext`，需 S 协调 208/契约侧补齐，并用真实 `submit_with_preflight` 路径复验）。另有 3 项 P2（P2-08 根校验过宽、Diff 预检 UI 线程同步 canonicalize、拒绝理由失败重试丢失）建议一并处理。复验放行建议：先完成 P1-1 端到端修复与真实链路用例，再复核 P2-1 的祖先 root / worktree 迁移 / 空根集边界。
