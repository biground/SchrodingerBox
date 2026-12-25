Verdict: approve_with_notes | P0: 0 / P1: 0 / P2: 0

# WO-213c · 独立代码审查 R2（R1 P2 整改 + P1-01 跨工单契约复核）

审查对象：`213c` 工作树分支 `wo/213c-wave2b-workspace-closure`，HEAD `9a117ca6f7aa4677fd45d723cbe5873cae7c6d6e`。
- 增量区间：`5809c2d94db4db3539edcf97458ea57e9a7a5aea..9a117ca6f7aa4677fd45d723cbe5873cae7c6d6e`（`a1c591f` 修复 R1 P2-1/P2-2/P2-3 + `9a117ca` 去重测试，+419 / −59）。
- 完整区间：`7b83f4245ba6be6f30427781d04d637ed8e384c3..9a117ca6f7aa4677fd45d723cbe5873cae7c6d6e`（7 文件，白名单内）。

## 1. 审查边界与独立证据

- 本轮**未运行 `cargo` / `rustc`**；未修改任何业务源码；唯一写入为本报告 `.workorders/213c/REVIEW_R2.md`。
- 独立执行只读命令：`git log`、`git diff --name-only/--stat/--check`、`git status --short`、`rg` 静态检索。`git diff --check` 无输出，工作树干净。
- **白名单核查通过**：完整区间仍严格为 7 个文件（`features/workspace/{diff_preflight,files_library,mod,review_pending,shell,tests}.rs` + `platform_open.rs`），无越界。
- **禁止调用核查通过**：6 个生产文件仍无 `.unwrap()` / `.expect(…)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`；`platform_open.rs` 仅既有 `#[cfg(test)]` 内命中，未在本区间改动。增量中出现的 `unwrap_or` / `unwrap_or_default` 非禁止调用。
- 编译、`rustfmt --edition 2024 --check` 退出码 0、`cargo check` 0 告警、`cargo test -p workbench-app-nsh --locked` 3/3 轮 276 passed / 0 failed 引用主监督 S 的串行实证，本轮未重跑。
- 为核验 P1-01 跨工单契约，只读查看了并行工单工作树 `wo__213e-wave2b-aux-composer-closure @ e213f97` 的 `features/composer/{preflight,queue}.rs`（不改动、不代审 213e 整体结论）。

## 2. R1 P2 整改逐项核验

| R1 项 | 结论 | 证据与核验要点 |
| --- | --- | --- |
| **P2-1** 可信根收紧与空集 fail-closed | ✅ 闭环 | `diff_preflight.rs:642-657` `normalized_path_is_strict_child_of` 只接受**严格子目录**（拒绝相等以外的父/祖先/兄弟前缀，如 `D:/`、`D:/parent`、`D:/parent/repo/..`、`D:/parent/repo-other`）；`660-681` `resolve_authoritative_worktree_root` 在存在 `thread_worktree_for` 时以 worktree 路径为**唯一权威根**（不再同时接纳迁移前工作区路径），否则回退线程绑定工作区路径，路径空白或线程/工作区缺失返回 `None`；`688-701` `anchor_root_matches_authoritative_root` 仅允许 `norm_anchor == norm_auth` 或严格子目录，`authoritative_root == None` 一律 `false`；`972-1004` `validate_structural_with_store` 在权威根为 `None` 时直接返回 `Blocked`（含明确可操作提示），不再静默放行。新增测试 `tests.rs:3364-3465` 覆盖驱动器根/父目录/`..`/兄弟前缀拒绝、verbatim+`.`+`..` 归一化精确命中、严格子目录命中、worktree 绑定后旧工作区 root 拒绝、孤儿/空路径工作区 fail-closed。 |
| **P2-2** UI 线程纯内存词法规范化 + 后台磁盘 canonicalize | ✅ 闭环 | `diff_preflight.rs:569-640` `normalize_root_lexical` 为纯内存实现（去 `\\?\`/UNC verbatim、`/` 归一、`.`/`..` 折叠、Windows 小写折叠、NUL/空串拒绝），UI 热路径 `validate_structural_with_store` / `anchor_root_matches_authoritative_root` 只调用该纯函数，`rg "std::fs::|canonicalize"` 确认 `diff_preflight.rs` 内所有文件系统访问（`:234-244`、`:711-712`）均位于后台 `blocking` 闭包或 `GitDiskDiffVerifier`（仅由 `blocking` 调用的 verifier）。`706-724` `verify_anchor_root_disk_canonical_blocking` 在异步 spawn 的 `blocking` 闭包内（`1698-1716`）对每个锚点重新 `canonicalize` 双侧并复跑包含判定，捕获符号链接越界，越界返回 `Blocked` 结果；`authoritative_root_bg` 在 spawn 前以纯模型读取取得（`1668-1672`）。`GitDiskDiffVerifier::verify_anchor`（`:234-244`）自身仍对目标文件 canonicalize 并做 `starts_with` 边界校验。 |
| **P2-3** 拒绝理由失败保留不丢失 | ✅ 闭环 | `review_pending.rs:204-211` 改为经 `pending_reason_draft_for` **非破坏性读取**并按原 `take_pending_reason_note_for` 规则 trim 后构造 `note`；仅在 `Accepted \| QueuedBackpressure`（`:240-243`）或测试态无回执兜底（`:299-301`）消费草稿；`Rejected(reason)` / `Disconnected` / 背压即时失败分支（`:244-297`）均保留 `pending_reason_drafts` 原文。新增测试 `tests.rs:3496-3564` 走真实 `bridge::dispatch::handle_intent`：无 transport 首次提交返回 `false`、状态 `Failed`、草稿原文保留；恢复 transport 重试后命令携带原拒绝理由且草稿仅在受理后清空。 |

## 3. P1-01 跨工单契约复核（213c 协调器 ↔ 213e 注册端）

> 213c 侧协调器未改动其队列项判定逻辑（R1 已验证正确）；R2 仅核验 213e 是否提供了 213c 期望的上下文契约。213e 自身仍处于 `R-213e` 复审，本节只做接口匹配结论。

| 213c 期望（`diff_preflight.rs`） | 213e 实际登记（`composer/preflight.rs @ e213f97`） | 匹配 |
| --- | --- | --- |
| `ui.preflight_context(request.request_id)` 必须存在且键为本次 `request_id` | `176-177` 在 `review_before_submit` **之前** `register_preflight_ctx_for_request`；`NeedPage/Loading` 仅在 request_id 变化时 rekey（移除旧、登记新，`230-233/282-285`）；`handle_preflight_revalidate_notice` 若缺则补登（`512-515`），rekey 路径 `rearm_pending_slot_for_continuation` 沿用同一 `ctx_queue_item_id`（`659-678`）；`Ready/StaleLocked/Blocked` 及移除队列项经 `cleanup_removed_preflight_contexts`/`remove_preflight_context` 回收 | ✅ |
| `ctx.draft_key == request.draft_key`、`ctx.draft_version == request.draft_version` | 登记取自同一 `PreflightReviewRequest` 的 `draft_key` / `draft_version`（`53-58`；revalidate 时 `req` 取自 snapshot 同值字段） | ✅ |
| `ctx.queue_item_id` 为 `Some(qid)` 且重验期间保持同一值 | `queue_item_id_for_context`（`36-43`）：`Queued { queue_item_id }` → `Some(q)`；`Direct/Steer + source_queue_id` → `Some("q-{id}")`。入队时 `queue.rs:114` 已把 payload 的 `submit_source` 统一改写为 `Queued { queue_item_id: "q-{queue_id}" }`，故非空且稳定；rekey/revalidate 均沿用同一值 | ✅ |
| `ctx.annotations_fingerprint == DiffPreflightCoordinator::annotations_fingerprint(&request.annotations)` | 213e 用 `store::diff_annotations_fingerprint`（`store/mod.rs:1044-1062`）：过滤 `is_diff_annotation`（`contracts/ports.rs:201-205` 即 `DIFF_ANNOTATION_TARGET_PREFIX` 前缀）与 213c `diff_preflight.rs:820-841` 的过滤条件、字段顺序、`\u{1f}` / `:` / `\u{1e}` 分隔符**逐字节一致** | ✅ |
| 队列 track 缓存键 `(draft_key, draft_version, fingerprint)`，revalidate 与 bridge 二次预检均应命中 | revalidate 复用 `snapshot.request_id`，缓存按内容寻址命中；bridge 第二次 `handle_submit_draft`（`dispatch.rs:3634`）登记自身 ctx 后以新 `request_id` 查询同一缓存键仍命中 | ✅ |
| 队列 track 生命周期不被 `DraftSaved` 误清 | 213c `invalidate_draft` 保留 `is_queued` 缓存与 `queue_item_id.is_some()` 的 in-flight track；213e 在 `Loading/NeedPage` 期间不回收 ctx，仅终态回收 | ✅ |

**结论**：213c 侧的 `PreflightTrackKey` / `CachedPreflightKey` / `request_still_matches_live_or_queue` 队列分支与 213e 的 `PreflightRequestContext` 注册端字段级精确匹配；R1 的 P1-1 在 213c 侧无剩余缺口，端到端闭环以 213e 合入及 S 计划的真实 208+210+211+bridge 验证为准（本轮无法运行，静态契约已核对一致）。

## 4. 回归与风险扫描（R2 增量）

- **Sync 模式与 `finish_pending_with_verifier`**：仅做词法根校验，不做后台磁盘 `canonicalize` 复查；生产默认协调器为 `DiffPreflightCoordinator::default()`（`Async` + `GitDiskDiffVerifier`，`diff_preflight.rs:758-765`），Sync 仅测试/API 使用，不影响生产安全边界。
- **磁盘复查失败回退**：`verify_anchor_root_disk_canonical_blocking` 在任一侧 `canonicalize` 失败时返回 `true`（沿用已通过的词法判定），随后 `GitDiskDiffVerifier` 对目标文件的 `canonicalize` 失败会返回 `Blocked` 结果，仍为 fail-closed，未发现可绕路径。
- **合法锚点不误杀**：锚点 `root` 由 `resolve_local_git_dir`（mod.rs:748-764）生成（worktree 优先，否则工作区路径），与 `resolve_authoritative_worktree_root` 取值完全同源；本地普通/归档（`viewing_archived_thread`）会话精确命中，远端 Diff 不允许创建行批注（`review_diff.rs:873` `!is_remote`），fail-closed 未切断合法本地发送路径。
- **既有测试适配**：4 个既有 workspace 测试补充 `make_test_workspace`（root 校验 fail-closed 所需）；`9a117ca` 仅删除重复的 `r213c_p2_*` 测试定义，当前 `tests.rs` 中 2 个新测试各存在 1 份、R1 的 8 组测试各存在 1 份（`rg "^fn "` 核对）。
- **213c 其余 R1 闭环项**：`files_library.rs` / `mod.rs` / `shell.rs` / `platform_open.rs` 在增量中未改动，R1 对 P1-06/07/08/09/10/12 与 P2-03/05/07 的闭环结论保持有效。

## 5. 非阻断观察事项（不计入 P2）

1. **磁盘 canonicalize 分支的单测覆盖**：`verify_anchor_root_disk_canonical_blocking`（符号链接越界分支）未被 `r213c_p2_1_and_p2_2_*` 直接覆盖（该用例走 Sync 模式）。逻辑已静态核对；如后续有 Windows 符号链接夹具，可补一条直接调用该 helper 的用例，避免回归。
2. **混合批注的终态优先级**：当 210 槽返回 `Blocked`/`StaleLocked` 而 211 Diff 槽仍 `Loading` 时，213e 按合并优先级视为本次提交终态并回收 `PreflightRequestContext`，213c 迟到的 Diff 完成因 ctx 缺失不写缓存/不发通知；该次提交本已失败且下一次重试会重新预检，不会卡死，属于可接受行为，可在 `R-213e` 交叉确认。
3. **发布门禁**：建议按 S 计划，在 `213c + 213d + 213e` 全部过审合入后执行真实 208（含 Diff 队列项冷缓存出队）+210+211+bridge 端到端矩阵，作为 `F-Wave2B` R2 终审的前置证据。

## 6. 结论

**`approve_with_notes`（P0: 0 / P1: 0 / P2: 0）。** R1 的 3 项 P2 均已实质闭环并通过新增回归测试覆盖；白名单、格式与生产安全调用合规；213c 侧 P1-01 协调器与 213e 的 `PreflightRequestContext` 注册契约字段级一致，213c 边界内无剩余阻断项。放行依赖：213e 过审合入后由 S 完成真实全链端到端复验。
