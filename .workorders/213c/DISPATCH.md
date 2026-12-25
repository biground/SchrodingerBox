# 派工任务书：`213c` — `F-Wave2B` R1 工作区右栏与 Diff 预检全量闭环（`features/workspace/**` + `platform_open.rs`）

- **基线与工作树**：切自 `213b` 合入后的 `feat/nsh-migration` HEAD；专属隔离工作树 `wo__213c-wave2b-workspace-closure`（分支 `wo/213c-wave2b-workspace-closure`）。
- **严格可写白名单（与其他两路 `213d`/`213e` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/workspace/**`
  2. `crates/app-nsh/src/platform_open.rs`
  - **严禁**修改其他任何目录（包括 `contracts/`、`store/`、`bridge/`、`shell/`、`features/{sidebar,transcript,composer,cards,message_extras,auxiliary,commands}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**；只允许 `rustfmt --edition 2024 --check` 与 `git`；严禁调用交互提问工具；
  - 生产代码严禁出现 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`。

---

## 必须 100% 闭环的 6 项 P1 + 4 项 P2（对照 `.workorders/F-Wave2B/AUDIT_REPORT_R1.md`）

### 1. P1-01（211 侧：`diff_preflight.rs`）— 队列项冷缓存异步预检正确缓存并发出续验通知
- 问题根因：`diff_preflight.rs:904–942` 在 `complete_async_verification_at` 中强制用实时草稿 `ui.model.borrow().draft_payload_for(owner_opt)` 比对 `draft_version` 和 `annotations_fingerprint`；而 208 入队后立即清空了实时草稿，导致队列项异步校验永远被静默丢弃、既不写缓存也不发 `PreflightRevalidateNotice`！
- 精确修复：
  - 通过 `213b` 在 `UiStore` 暴露的 `ui.preflight_context(request_id)` 区分**实时草稿请求**与**不可变队列项请求**（`ctx.queue_item_id.is_some()`）：
    - **实时草稿请求**：保留既有实时草稿 `version` + `fingerprint` 核对（用户改动或切走则丢弃）；
    - **队列项请求**：绝不比对已清空的实时草稿！改为核对 `ui.preflight_context(request_id)` 仍然存在且 `ctx.draft_key == draft_key && ctx.draft_version == draft_version && ctx.annotations_fingerprint == fingerprint`（即该队列项未被取消/移除/失效）；
  - 将 `in_flight`、`latest_version_by_draft`、`cached` 的键从仅按 `draft_key` 升级为区分 `(draft_key, queue_item_id)`（或缓存键同时包含 `(draft_key, draft_version, fingerprint)`），确保同一会话的实时草稿与队列项并发等待时互不覆盖、且 `bridge/dispatch.rs` 二次预检（只传 `PreflightReviewRequest`）也能精确命中已验证缓存！
  - 验证通过后写入缓存并发出 `PreflightRevalidateNotice { request_id, draft_key, draft_version, source_slot: PREFLIGHT_SLOT_DIFF_ANNOTATIONS }`。

### 2. P1-06（211 侧：`workspace/{mod,review_pending}.rs`）— 精准消费 Watch 审批定位四元组
- 在 `workspace/mod.rs` 的 intent handler 中消费 `213b` 固化的 `ACTION_DOMAIN_WORKSPACE` + `ACTION_INSPECT_APPROVAL`（使用 `InspectApprovalPayload::decode`，同时兼容旧 `cards / inspect_approval` 的 `host|workspace|thread|interaction` 格式作为兜底）；
- 在 `review_pending.rs` 中：
  - 根据四元组 `(host_id, shared_workspace_id, thread_id, interaction_id)` 精确查找对应待处理审批项并强制设为 `pending_compare.primary`（绝不被旧 `pending_compare.primary` 遮盖！）；
  - 若目标已解决或不存在于当前待处理列表，**清空旧选中项**并弹出明确提示 Toast（例如「该审批已处理或已失效」），绝不继续显示旧审批 X 并让按钮误绑 X！

### 3. P1-07（211 侧：`workspace/{mod,review_pending}.rs`）— 接入统一共享审批防重锁
- 移除独立的 `pending_submitting` 本地解耦锁（或使其仅作为本地视图状态投影），全部审批提交改为使用 `213b` 提供的 `UiStore` 统一锁 `SharedInteractionKey`（`ui.begin_interaction_submission` / `ui.is_interaction_submitting` / `ui.interaction_submission_state`）；
- 移除 `finish_local_pending_submit` 在派发后立刻清锁的缺陷！锁由 `bridge/dispatch.rs` 与 `bridge/reducer.rs` 在「立即发送失败/断连/背压耗尽」或「交互已解决/后端报错」时统一释放；
- 保证 209 卡片与 211 审批详情针对同一 `(host_id, shared_workspace_id, thread_id, interaction_id)` 共享同一把锁，在途期间禁用重复提交，不同交互互不影响，失败后才允许重试。

### 4. P1-08（211 侧：`workspace/{mod,shell,files_library,review_diff,diff_preflight}.rs`）— 异步任务改挂稳定长生命周期 Owner + 取消/失败必清等待态
- 参照 `features/commands/palette.rs:1230` 的稳定 Owner 模式：在 `WorkspaceController`（于 `shell::mount_workspace_shell` 外层持久挂载点创建或捕获根稳定 `Owner`）中保存稳定 `task_owner: RefCell<Option<Owner>>`，将以下三处异步任务改为在稳定 Owner 作用域内 `spawn`（严禁挂在会被 `local_rev` / `diff_section_mode` 重绘销毁的内层 `dynamic` Owner 上！）：
  1. **HTML 预览截图/解析**（`mod.rs:977–1089`、`files_library.rs:1805–1824`）；
  2. **Worktree Git 刷新**（`mod.rs:662–740`、`review_diff.rs:304–383`）；
  3. **Diff 异步预检**（`diff_preflight.rs:1140–1162`）；
- **铁律**：上述三处异步任务无论成功、失败（`blocking` Err）还是被取消/析构（可配合轻量 `Drop` guard 释放 `in_flight` / `git_refreshing_scope` / `html_loading`！），均**必须归零对应等待状态**并递增 `bump_local()`，同时保留 `req_gen`、`scope`、`git_epoch` 代次核验防旧结果回写！
- 针对 `diff_preflight.rs:1140–1162`：`blocking` 失败时也要清理 `in_flight` 并发出失败结果/续验通知，绝不让 208 永远卡在 `Loading`。

### 5. P1-09（`workspace/mod.rs`）— Git 刷新回写前核对版本、ID 与锚点，绝不覆盖用户新编辑/删除
- 修改 `workspace/mod.rs:691–787`：
  - 后台检查启动前记录 `started_draft_version` 与每条批注的 `(ann.id, ann.quote, ann.note, ann.source_start, ann.source_end, anchor)`；
  - 回调进入 `apply_diff_annotation_checks` 时，**重新读取当前实时 `ui.model.borrow().draft_payload_for(Some(tid))`**：
    - 若草稿版本已变化，或当前草稿中已找不到该 `ann.id`（用户已删除或已入队清空），或锚点/目标已变更（用户已重绑）→ **严格丢弃该条旧回写**，绝不复活已删除批注！
    - 若批注仍在且锚点未变（即使仅改了备注也以**当前最新 `live_ann`** 为底本仅补标 `stale`，绝不用启动前的旧克隆覆盖新备注！），派发 `UpsertAnnotation` 时必须携带 `expected_version: Some(current_draft.version)`！

### 6. P1-10（`workspace/{mod,files_library}.rs`）— Library 历史页、HTML 详情与迟到任务按完整目标键严格隔离
- 定义完整目标键 `LibraryTargetKey { is_remote: bool, host_id: Option<String>, workspace_scope: String, thread_id: String }`（本地用规范化工作区根/ID，远端用 `(host_id, shared_workspace_id, thread_id)`）；
- 改造 `workspace/mod.rs:301–329, 937–1003` 与 `files_library.rs:1022–1065, 1279–1285, 1343–1420`：
  - 检视器分页缓存、HTML 详情状态、迟到任务回写全部按 `LibraryTargetKey` 索引与校验；
  - 远端会话严禁扫描本地检视器页，本地同名 `thread_id` 与远端同名 `thread_id` 或不同宿主同名 `thread_id` 之间 100% 零复用、零泄漏！

### 7. P1-12（211 侧：`workspace/mod.rs`）— 让全部 8 个 `workspace-211:*` 命令 + 文件预览可执行
- 在 `workspace/mod.rs` 将 8 个 `workspace-211:*` 注册命令全部升级为 `cx.ports.palette_commands.register_with_handler(spec, ...)` 绑定真实执行动作（打开对应 `RightPanelRoute`、切换 `DiffSectionMode::WorktreeGit`、切换右栏开关等），并在 `workspace` 的 `intent_handler` 中也兼容 `domain == "palette"` 且 `action.starts_with("workspace-211:")`；
- 同时确保 `workspace / open_file_preview` 与 `workspace / preview_artifact` 两条动作名都能在文件树中选中并打开目标文件预览！

### 8. P2-03（211 侧：`workspace/mod.rs:1709–1729`）— 仅针对自身 `LibraryInspector` 分页事件清理 Library loading
- 在 `CoreEventObserver` 中核对事件确属 `PageConsumer::LibraryInspector`（或当前 `LibraryTargetKey` 与在途请求游标/代次匹配），无检视器页或属于主对话流的分页事件绝不误清 Library loading 状态。

### 9. P2-05（211 侧：`workspace/{mod,shell}.rs`）— 移除直接 `model.borrow_mut().mark_thread_changes_read`
- `workspace/mod.rs::maybe_mark_changes_read` 改为只读检查条件后，直接派发 `UiIntent::DispatchCore(Box::new(UiCommand::MarkChangesRead { thread_id: tid }))`，由 `213b` 统一在 `bridge/dispatch.rs` 内完成乐观标记与信号更新，彻底遵守单写者边界。

### 10. P2-07（`workspace/{mod,files_library}.rs` + `platform_open.rs`）— 将 HTML 路径规范化/类型检查/指纹访问移入后台 `blocking`
- 将 `files_library.rs:422–454, 1805–1824`、`workspace/mod.rs:977–993`、`platform_open.rs:571–581` 中启动异步任务前的同步 `canonicalize` / 文件元数据 / 缓存指纹 I/O 整体移入后台 `blocking` 任务内部执行，同时保留规范化路径的可信范围校验。

### 11. P2-08（`workspace/diff_preflight.rs`）— 重新绑定核验编码根与当前可信工作区根 + epoch 并发竞态保护
- 在 `diff_preflight.rs` 校验 Diff 锚点时，将锚点编码的 `root` 与当前目标会话/工作区的规范化可信根进行核对；若不匹配（如线程迁移或历史草稿携带旧 root），显式要求重绑或返回 `Blocked`/`StaleLocked`，绝不静默检查旧目录；
- 核验 `git_epoch` 变更与异步回调同时发生时，旧结果不能写入缓存解锁，且当前等待项必须收到重试或明确终态通知（不卡死）。

---

## 单元测试要求（写入 `features/workspace/tests.rs`）
1. **P1-01**：实时草稿清空后，队列项异步 Diff 校验完成仍成功缓存并发出 `PreflightRevalidateNotice`；并发实时草稿 + 队列项互不覆盖；
2. **P1-06**：已有选中 X 时收到 Watch 的 `InspectApprovalPayload(Y)` 精确切换到 Y；同名交互跨本地/远端精确匹配；目标已解决时清空旧选择并提示；
3. **P1-07**：与 `UiStore` 统一锁联动，卡片或详情任一侧在途时另一侧拒绝重复派发，失败后解锁，不同交互独立；
4. **P1-08**：Drop/取消/失败均清零 `git_refreshing_scope`、`html_loading` 与 `diff_preflight.in_flight`；
5. **P1-09**：Git 刷新期间修改备注、删除、重绑、入队清空 4 种场景下，旧检查返回 stale 绝不复活或覆盖最新草稿；
6. **P1-10 & P2-03**：同 `thread_id` 本地与远端互相切换，Library 页与 HTML 详情 100% 隔离；主流分页事件不误清 Library loading；
7. **P1-12**：全部 8 个 `workspace-211:*` 命令经 `palette_commands.execute` 真实生效 + `open_file_preview`/`preview_artifact` 触发预览；
8. **P2-05 & P2-07 & P2-08**：`maybe_mark_changes_read` 不再直接写 `model`；旧 root 编码锚点被拒/要求重绑；`git_epoch` 竞态不卡死。

## 交付要求
- `rustfmt --edition 2024 --check` 覆盖全部修改文件 `exit=0`；
- `git diff --name-only <base>..HEAD` 严格仅含白名单文件，`git status --short` 干净；
- 严禁运行 `cargo` / `rustc`；提交至 `wo/213c-wave2b-workspace-closure` 并回报 HEAD SHA 与逐条验证摘要。
