REVIEW 212 5af8b17dde0d98a39ac5ecbaa7e14610a52c38a7 approve_with_notes

# R-212 Round 2 增量复审报告（WO-212 · `features/auxiliary/**`）

- 工单：`212` — Wave 2B 辅助区 `/btw` 旁路提问面板 + 全局 Scratchpad 草稿纸
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__212-feature-auxiliary`
- 被审精确 HEAD：`5af8b17dde0d98a39ac5ecbaa7e14610a52c38a7`（`git rev-parse HEAD` 已核对；`git status --short` 为空）
- 前序被审 HEAD：`b5febd5a1414fef349fba45f2588748158c54fa0`
- 全量基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 增量补丁：`.workorders/212/REVIEW_DIFF_R2_INCR.patch`（1348 行，与 `git diff b5febd5..5af8b17 | wc -l` 一致）
- 审查方式：只读对抗复审；**未修改任何业务源码**；**未运行 `cargo` / `rustc`**；仅使用 `read` / `rg` / `git`。
- 编译/测试事实沿用 S 串行核验记录：`rustfmt --edition 2024 --check` exit=0；`cargo check -p workbench-app-nsh --bins --tests --locked` exit=0、0 warnings；3 次 `cargo test -p workbench-app-nsh --locked` 全通过（117 passed，较 R1 113 增加 4 个新测试，`tests.rs` 共 14 个 `#[test]`）。

## 0. 裁决摘要

R1 两个阻断项 **P1-1 / P1-2 均已真实闭环并补齐回归测试**；高价值 P2（P2-1、P2-2、P2-3、P2-6、P2-7、P2-8、P2-12、P2-13 及 P2-17 测试缺口）均已修复。未发现新引入的 P0/P1 缺陷，也未发现回归。剩余仅少量非阻断 P2 备注（含本次修复附带的两处轻微边缘问题与 R1 未修的低优先项），故裁决 **`approve_with_notes`**。

---

## 1. R1 阻断项闭环核验（PASS）

### P1-1（R1）：Scratchpad 送入/替换主输入框未清除 annotations / references —— **已修复 ✓**

- 证据：
  - `scratchpad.rs:544-620`：`ComposerContentSnapshot` 新增 `annotation_ids: Vec<String>`、`reference_uris: Vec<String>`；`is_empty` 同时检查两者；新增 `capture_for_target(ui, &DraftTarget)`，按显式 target 解析 owner（`Current` 才读活动指针，`LocalNewThread→None`，`Thread(k)→Some(k)`），从 `model.draft_annotations_for(owner)` / `draft_references_for(owner)` 采集 id/uri；`capture_from_store` 委托为 `capture_for_target(..., &DraftTarget::Current)`。
  - `scratchpad.rs:1459-1510`：`build_replace_composer_intents(target, previous_composer, draft, clear_annotations_and_refs)`；当开关为 `true` 时在写新内容前依次派发 `DraftMutation::RemoveAnnotation(id)` 与 `DraftMutation::RemoveReference(uri)`。已核对 `dispatch.rs:2017-2029` 与 `core/model/mod.rs:8566-8576,8624-8636`：`RemoveReference` 按 `uri`（或 thread_id）匹配、`RemoveAnnotation` 按 id 匹配，采集字段与语义一致。
  - 调用点取值正确：Scratchpad 发送 `request_send_note_to_composer`（`scratchpad.rs:1358-1361`，`true`）、3 路冲突 `resolve_send_conflict`（`scratchpad.rs:1404-1409`，`true`）、`save_composer_to_scratchpad` 清空输入框（`mod.rs:379`，`false`，与 GPUI 基线 `clear_annotations_and_refs = false` 一致）。
  - 回归测试：`tests.rs:1064` `scratchpad_direct_replace_and_save_replace_clear_annotations_and_references` 覆盖含 text+annotation+reference 的输入框分别走 `DirectReplace` 与 `SaveCurrentAndReplace`，断言新正文/附件到位、批注与引用清空、旧正文备份为草稿；并验证空草稿不可发送。断言充分，能有效防止回退。

### P1-2（R1）：`save_composer_to_scratchpad` 丢弃 `flush_now` 结果 —— **已修复 ✓**

- 证据：`mod.rs:327-396`（对应自定义动作 `save_composer_to_scratchpad`）
  - 先按显式 `target = BtwOwnerScope::from_store(...).draft_target` 采集 `ComposerContentSnapshot::capture_for_target(ui, &target)`，空内容早退（`Info` Toast）；
  - 记录 `prev_active/prev_dirty/prev_due` 后插入 note 并 `flush_now()`，随后 `sync_conflict_overlay_flag(ui, open)`；
  - 按结果分支：
    - `Saved` → 才派发 `build_replace_composer_intents(..., false)` 清空输入框 + `Success`「已保存到全局草稿纸」；
    - `ExternalConflictDetected` → 保留主输入框内容 + `Warning`「…请先处理冲突后再保存（主输入框内容已保留）」；
    - `Error(_)` → 回滚内存插入（移除新 note、恢复 active/dirty/due）+ `Error` Toast，主输入框保留；
    - `NotDue` → 无副作用（保守不清空）。
  - 回归测试：`tests.rs:1266` `save_composer_to_scratchpad_preserves_composer_on_external_conflict_and_clears_on_success`：真实临时目录落盘种子 → 外部改写 JSON → 调用 `save_composer_to_scratchpad`，断言主输入框文本保留、`external_conflict` 与 `overlays.scratchpad_conflict_open` 均置位、Toast 为 `Warning`；随后 `KeepLocal` 解决，再保存成功时断言清空正文、保留原有批注（基线 `clear_annotations_and_refs=false` 语义）、Toast 为 `Success`。覆盖完整。

---

## 2. 已修复 P2 核验表

| R1 编号 | 状态 | 核验依据 |
| --- | --- | --- |
| P2-1：无指纹时 `flush_now` 静默覆盖外部新建文件 | **已修 ✓** | `scratchpad.rs:1241-1252` 改为 `matches_synced = last_synced_fingerprint.is_some_and(...)`，`last_synced == None` 且有磁盘文件 + `dirty` 时同样判外部冲突；无文件（`Ok(None)`）首写路径不受影响。测试 `tests.rs:1414` 覆盖 |
| P2-2：非 dirty 重载空 notes 不补默认草稿 | **已修 ✓** | `scratchpad.rs:1204-1211` 重载后 `notes.is_empty()` 时补建「草稿 1」并设 active，与 `load_initial`/`resolve_external_conflict` 对齐。测试 `tests.rs:1414` 覆盖 |
| P2-3：`capture_from_store` 用活动 owner 与冻结 target 错位 / 冲突解决重捕获 | **已修 ✓** | `scratchpad.rs:584-620` `capture_for_target`；`dispatch_send_note_action:2899-2902` 先定显式 target 再捕获；`apply_send_conflict_choice:3131-3143` 从 `send_conflict.target` 取冻结目标再捕获。`has_confirmed_slash` 保留跨域注释（NSH frozen 契约限制，合理） |
| P2-6：`/btw` 动态未订阅 `composer_rev`/`workspace_rev` | **已修 ✓** | `btw.rs:1345-1350` 增加 `composer_rev`、`workspace_rev` 订阅，覆盖两种 `ActiveThreadSignal::default()` 空白态互切 |
| P2-7：`open_*_route_on_store` 绕过 `OpenRightRoute` 副作用 | **已修 ✓** | 删除两个直改 layout 的 helper（`btw.rs`/`scratchpad.rs`），`mod.rs:169-173` 新增 `open_aux_right_route` 通过 `emit(UiIntent::OpenRightRoute(route))` 走 frozen dispatch（获得 LibraryInspector 失效、窄屏抽屉关闭、`dirty.workspace`），再 bump `aux_rev`；所有 4 处调用已替换，无残留引用 |
| P2-8：空草稿列表卡可发送/引用 | **已修 ✓** | 后端 `request_send_note_to_composer:1351-1353` 空草稿直接返回 `None`；UI `scratchpad.rs:2593-2594,2713-2788` 按 `note_has_content` / `note_has_text` 禁用按钮（visually dim + 不绑定 `on_press`）；测试 `tests.rs:1064` 尾部覆盖空草稿发送 |
| P2-12：静默无提示 / 假成功提示 | **已修 ✓** | `mod.rs:306-310` 补 `Info`「暂无可插入的旁白结论」；`keep_local_scratchpad`/`reload_scratchpad_from_disk`（`mod.rs:413-449`）先记录 `had_conflict`，无冲突时不再弹虚假成功提示 |
| P2-13：生产路径 `unreachable!()` | **已修 ✓** | `scratchpad.rs:722` 改为 `Cancel => return None`（前置 `if` 仍保留，语义一致）。当前 `mod.rs`/`btw.rs`/`scratchpad.rs` 已无 `unwrap()/expect()/panic!/unreachable!/todo!/unimplemented!` |
| P2-17：测试缺口 | **大部分已补 ✓** | 新增 4 个测试覆盖：follow-up/retry/stop/close 状态机与取消、observer 路径错 `thread_id` 丢弃、调色板 3 条命令注册、DirectReplace 批注/引用清理、保存冲突/成功双路径、P2-1/P2-2 外部文件场景、空草稿守卫 |
| P2-11（部分）：`remove_queue_item` 留空 Vec | **已修 ✓** | `btw.rs:780-785` 移除后若空则 `self.queues.remove(owner_key)`（NLL 借用安全，编译核验通过） |

---

## 3. 剩余 / 新增 P2 备注（非阻断）

| # | 位置 | 说明 | 建议 |
| --- | --- | --- | --- |
| N1（新增·轻微） | `mod.rs:349-361`（save 失败回滚）+ `scratchpad.rs:869-871`（`mark_dirty`） | `Error` 回滚恢复了 `dirty`/`next_flush_due_ms`/`active_note_id`，但未回退 `edit_revision`（`save_composer_snapshot` 内 `mark_dirty` 已 +1）。若回滚前本就有 pending dirty 编辑且已有防抖定时器（期望旧 rev），定时器触发时 `edit_revision != expected_rev` 会直接 return，导致原有未落盘编辑的自动防抖保存被跳过，直到下一次编辑/手动保存/重开面板。数据仍在内存且可手动保存，非丢失 | 回滚时同步恢复 `edit_revision`（一并保存 `prev_rev = guard.scratchpad.edit_revision`），或回滚后以新 rev 重新 `schedule_debounced_scratchpad_flush` |
| N2（新增·轻微） | `mod.rs:352-361` + `scratchpad.rs:1042`（`save_composer_snapshot`） | `Error` 回滚仅从内存 `notes` 移除新 note，但 `save_composer_snapshot` 已同步 `mirror_sqlite_upsert(&note)` 写入 SQLite legacy 镜像表，回滚未 `mirror_sqlite_delete`。JSON 为权威源，仅当 JSON 日后被删且触发迁移时可能出现幽灵草稿 | 回滚分支补 `guard.scratchpad.persistence.mirror_sqlite_delete(&saved_note.id)`（或把 SQLite mirror 延后到落盘成功后） |
| N3（R1-P2-4 未修） | `btw.rs:936-943`（`submit_follow_up`）、`btw.rs:984-990`（`retry_explain`） | `workspace_path`/`model_id` 仍取自 `model.active_display_thread()`/`active_session_local_path(model)`，而非会话冻结的 `sess.owner` 对应线程；正常 UI 因展示 key 跟随 active scope 不触发，仅在显式 owner_key 跨会话调用时可能传入当前线程的 workspace/model | 从 `sess.owner` 解析来源（或 owner 与 active 不一致时回退 `None`） |
| N4（R1-P2-5 未修） | `mod.rs:190`、`btw.rs:663` | `pending_selection` 仍为全局单槽，未按 owner scope 键控；依赖 207 在正确时机写入或改走 `enqueue_btw_selection` | 按 `storage_key` 键控或文档约定由 207 即时派发 custom action |
| N5（R1-P2-9/P2-10/P2-11 未修部分） | `scratchpad.rs:873-886`（`select_note` 不持久化）、编辑不置顶、`create_note` 命名可重名；`render_scratchpad_panel` 渲染期 `read_disk`+sha256；`write_local_snapshot_to_disk`/`delete_note` 同步开 SQLite mirror；`<15px` 检查不变；`btw.rs:796-811` `clear_queue` 仍保留空 Vec key | 均与基线同构或纯性能/体验级，后续择机优化 |
| N6（R1-P2-14/P2-15/P2-16 未修） | `scratchpad.rs` 粘贴错误静默 / `decode_file_uri_to_path` 仅解码 `%20`；`btw.rs:661,703,2159,2458` `pinned_view_owner_key` 与 `switched_away_from_origin` 仍为不可达死代码；防抖定时器无退出前 flush 钩子 | 低优先清理/增强；`flush_scratchpad` 动作已可用于退出/隐藏前 flush 接线 |
| N7（设计备注） | `mod.rs:367-373` | `ExternalConflictDetected` 时新 note 保留在内存 `notes` 且切换为 active；若用户随后 `KeepLocal`，草稿纸与保留的主输入框会各有一份相同正文（可由用户自行清理）；若 `ReloadFromDisk` 则内存 note 丢弃但主输入框正文仍在，无数据丢失 | 可接受；若追求无重复，可在冲突提示中说明或冲突期间不切换 `active_note_id` |

---

## 4. 回归与红线复查（PASS）

| 检查项 | 结果 | 证据 |
| --- | --- | --- |
| 全量改动仍在 4 文件白名单内、0 触碰冻结父文件 | 通过 | `git diff --name-status 209552c..5af8b17`：`A btw.rs / M mod.rs / A scratchpad.rs / A tests.rs` |
| 增量改动范围 | 通过 | 仅 `btw.rs`(+31/-…) `mod.rs` `scratchpad.rs` `tests.rs`；无 `Cargo.toml/lock`、无 contracts/bridge/shell/store 改动 |
| 生产路径 `unwrap()/expect()/panic!/unreachable!` | 通过 | `mod.rs`/`btw.rs`/`scratchpad.rs` 0 命中 |
| `< 15px` 字号红线 | 通过 | 所有 `text_size` 仍为 `font_px`（`theme.typo.ui_size.max(15.0)`）或同等 clamp；新增 disabled 按钮文案仍用 `font_px` |
| 显式 `DraftTarget` 纪律 | 通过 | 新增 `capture_for_target` 强化；`MutateDraft` 全部显式 `target_owner`；无 `None`（Current）生产派发 |
| `/btw` 隔离与状态机无回归 | 通过 | btw.rs 仅 3 处改动（空队列清理、动态订阅、删除旧 route helper）；R1 核心隔离逻辑未动；新增测试覆盖 retry/follow-up/stop/close 与 observer 错 thread 丢弃 |
| 外部冲突双向解决无回归 | 通过 | R1 外部冲突测试保留；新增 P2-1/P2-2 与 P1-2 测试；`keep_local`/`reload` 仅加 `had_conflict` 守卫 |
| 测试数量与命名 | 通过 | `tests.rs` 14 个 `#[test]`；S 记录 117 passed / 3 连跑全通过，新增 4 测试数与 113→117 一致 |
| 无新增 `#[allow]` / 隐藏告警 | 通过 | 仅保留既有 2 处 `#[allow(clippy::too_many_arguments)]`（`btw.rs:1405,2117`）；S 记录 cargo check 0 warnings |

---

## 5. 结论

- **P1-1 / P1-2：确认闭环**（实现 + 回归测试双证据）。
- **高价值 P2：确认闭环**（P2-1/P2-2/P2-3/P2-6/P2-7/P2-8/P2-12/P2-13/P2-17 及 P2-11 部分）。
- **无新 P0/P1，无回归**；剩余 N1–N7 均为非阻断 P2/备注（其中 N1/N2 为 R1 P1-2 修复附带的两处边缘细节，建议顺手修正；N3–N6 为 R1 已有低优先项）。

机读裁决：`REVIEW 212 5af8b17dde0d98a39ac5ecbaa7e14610a52c38a7 approve_with_notes`
