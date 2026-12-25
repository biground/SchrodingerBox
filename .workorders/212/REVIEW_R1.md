REVIEW 212 b5febd5a1414fef349fba45f2588748158c54fa0 request_changes

# R-212 Round 1 独立对抗审查报告（WO-212 · `features/auxiliary/**`）

- 工单：`212` — Wave 2B 辅助区 `/btw` 旁路提问面板 + 全局 Scratchpad 草稿纸
- Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__212-feature-auxiliary`
- 分支：`wo/212-feature-auxiliary`
- 被审精确 HEAD：`b5febd5a1414fef349fba45f2588748158c54fa0`（`git rev-parse HEAD` 已核对；`git status --short` 为空）
- 基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- Diff 补丁：`.workorders/212/REVIEW_DIFF_R1.patch`（`git diff 209552c..HEAD | wc -l` = 7597，与补丁行数一致）
- 审查方式：只读对抗审查；**未修改任何业务源码**；**未运行 `cargo` / `rustc`**；仅使用 `read` / `rg` / `git` / 只读脚本核对。
- 参照基线：
  - `crates/app/src/right_panel/btw.rs`（WO-120A/120B）
  - `crates/app/src/right_panel/scratchpad.rs`、`crates/app/src/layout/scratchpad.rs`（WO-138）
  - `crates/app/src/layout/transcript.rs`（`/btw` 状态机与命令派发）
  - `crates/app-nsh/src/contracts/**`、`bridge/dispatch.rs`、`bridge/reducer.rs`、`bridge/pump.rs`、`third_party/nsh/nsh-core`（验证契约与响应式运行语义）

## 0. 裁决理由（TL;DR）

主体实现质量高：`AuxSlotPort` 完整替换、`aux-212` observer/intent handler 注册正确、`/btw` 的 `(request_id, host_id, thread_id)` 隔离与「原发起目标 `DraftTarget` 回插」实现严谨且有针对性测试、Scratchpad 独立 JSON 持久化/防抖/外部冲突双向解决路径齐备、无 `<15px` 字号、生产路径无 `unwrap()/expect()`、改动严格落在白名单 4 文件内。

但发现 **2 个 P1 级实质缺陷**，均位于 Scratchpad → 主输入框的核心发送/保存链路，会造成用户可见的数据错误或数据丢失：

1. **P1-1（阻断）**：Scratchpad「送到输入框」的 3 路冲突替换（`DirectReplace` / `SaveCurrentAndReplace`）与直接替换路径只清理了主输入框的 text / images / files，**完全没有清理主输入框原有的 annotations（引用/批注）与 references（线程引用）**；与 GPUI 基线 `apply_scratchpad_draft_into_main_composer(..., clear_annotations_and_refs = true)` 直接相悖，也与弹窗文案「直接替换（丢弃当前输入框内容）」相悖。旧引用芯片会残留并附着到新草稿正文上，随后随用户发送进入模型上下文（且 `SaveCurrentAndReplace` 生成的备份草稿也不含这些批注/引用，等于把它们从旧内容上剥离后错误改挂到新内容）。
2. **P1-2（阻断）**：`mod.rs` 的 `save_composer_to_scratchpad` 自定义动作（对应已注册调色板命令 `aux.save_composer_to_scratchpad`）**丢弃了 `flush_now()` 的返回值**：当落盘被外部磁盘冲突阻断（`ExternalConflictDetected`）或写盘失败（`Error`）时，仍照常派发 `MutateDraft` **清空主输入框**并弹出 `Success`「已保存到全局草稿纸」。若用户随即退出（或之后在冲突横幅选择「重新加载磁盘」），刚被清空的输入框正文将无任何落盘副本而丢失，属数据丢失路径 + 虚假成功提示。

按审查口径「仅 P0/P1 实质缺陷判 `request_changes`」，裁决为 **`request_changes`**；其余问题均归 P2 建议，随本轮或后续一并处理。

---

## 1. 范围与红线核验（通过）

| 检查项 | 结果 | 证据 |
| --- | --- | --- |
| 改动严格限定 `crates/app-nsh/src/features/auxiliary/**` | 通过 | `git diff --name-status 209552c..HEAD`：`A btw.rs` / `M mod.rs` / `A scratchpad.rs` / `A tests.rs`，0 触碰 42 份冻结父文件 |
| 未改 `features/mod.rs`、`contracts/**`、`bridge/**`、`shell/**`、`store/**`、`Cargo.toml/lock` | 通过 | 同上 |
| 未被审代码含生产路径 `unwrap()` / `expect()` | 通过 | 仅 `scratchpad.rs:695` 有 `unreachable!()`（其上方 `if resolution == Cancel { return None; }` 已守卫，不可达） |
| UI 文本/按钮字号 `>= 15px` | 通过 | 全部 `text_size(font_px)`，`font_px = px(theme.typo.ui_size.max(15.0))`；冲突弹窗标题 `px(theme.typo.prose_size.max(15.0))`；无 `< 15px` 字面量；所有 `text(` / `input()` 均带 `text_size`（脚本核查 41/37 处 `text(` 全覆盖） |
| 无原始 `StreamTextDelta` 订阅 | 通过 | 静态测试覆盖；源码无该 token |
| 未读取活动指针替代显式 `DraftTarget` | 通过 | 所有 `MutateDraft` 均显式 `target_owner`（`btw.rs:595,611`；`scratchpad.rs:1389,1417-1448`）；无 `target_owner: None` 的生产派发 |
| `AuxSlotPort` 完整实现供 211 消费 | 通过 | `mod.rs:450-480` 的 `LiveAuxSlotPort`；`workspace/mod.rs:24-25` 已对接 |
| 未运行 `cargo` / `rustc` | 遵守 | 本审查仅只读检查；编译/测试事实沿用 S 串行核验记录（`rustfmt --check` exit=0；`cargo check` 0 warnings；3 次 `cargo test` 113 passed） |

---

## 2. 需求与 GPUI 基线 1:1 对照

### 2.1 `/btw` 旁路提问

| 项 | 结论 | 说明 |
| --- | --- | --- |
| 两阶段状态机（Queue 零请求收集 / Session 冻结快照只读旁白） | 对齐 | `BtwSessionState::{start_explain_session, append_follow_up, prepare_retry, reset_and_clear}` 与基线 `crates/app/src/right_panel/btw.rs:158-352` 逐字段一致（快照上限 560B/条、4096B 总、8 条尾；`build_btw_explain_prompt` 复用 core） |
| 回包按 `request_id` + 所属 `(host_id, thread_id)` 严格核对 | 通过（附注） | `in_flight_owners: request_id -> (owner_key, host_id, thread_id)`；`observe_core_event` 绑定 request→owner 后校验事件 `thread_id`；`handle_delta_with_host`/`handle_finished_with_host` 双向核对 host+thread（`btw.rs:1057-1145`）。注：`CoreEvent::BtwExplainDelta/Finished` 结构本身不含 `host_id`，host 只能通过 `request_id` 绑定间接校验（`observe_core_event` 传入 `expected_host` 使 host 比较退化为自比较）——这是 frozen core 事件形状的限制，隔离语义仍成立（不同 host 的同名 thread 使用不同 `request_id`），可接受但应在注释中明确 |
| 迟到/取消/被覆盖请求回包丢弃 | 通过 | 覆盖启动新请求时先删除旧 `in_flight_owners` 并返回 `cancel_request_id`；`stop_explain`/`close_and_clear` 同步清理；`CancelBtwSideExplain` 触发的 core Finished 因 map 已删被丢弃，不重复落状态（测试 `btw_verifies_request_id_and_session_identity...` 覆盖 supersede） |
| 原目标回插（显式 `DraftTarget`） | 通过 | `BtwOwnerScope` 冻结 `DraftTarget`（`LocalNewThread`→`Some("")`，本地→`Thread(tid)`，远端→`Thread(remote::host::tid)`，远端新会话→`Thread(remote_new::host::sw)`），`build_cite_quote_intent`/`build_insert_text_intent` 严格用 `owner.draft_target`；测试覆盖本地切走、本地空态切走、远端与本地同名 tid 隔离三种情况 |
| `/btw` 队列语义 | 对齐 | 收集去重、每片段追问、引擎选择、统一提问、`发送并打开侧边解释`、停止/重试/返回队列/关闭清空；队列发送后不自动清空（与基线一致） |
| `TriggerSelectionAction(SendToBtw)` + `CoreEvent` 注册 | 通过 | `AUX_DOMAIN_ID = "aux-212"`，`register_event_observer` + `register_intent_handler` 均在 `install_with_persistence` 中完成 |
| 划词 payload 获取 | **P2 备注（跨域）** | `pending_selection` 在生产代码中无写入方；207（transcript）为占位实现。当前 `SendToBtw` 走 `extract_fallback_selection_from_active_thread` 回退为「最后一条非空消息整段（截断 240B）」，并非用户真实划词；且该槽位未按 owner scope 键控（见 P2-5）。212 已提供 `Custom{domain:"aux-212",action:"enqueue_btw_selection",payload}` 供 207 接入 |

### 2.2 Scratchpad 全局草稿纸

| 项 | 结论 | 说明 |
| --- | --- | --- |
| 全局共享、无 model/thinking 控件 | 通过 | 头部仅「全局共享 · 所有会话可见」+ 状态标签；无任何模型/思考控件 |
| 独立 JSON 持久化（`scratchpad_notes.json`）+ 原子写 + SQLite 一次性迁移 | 通过 | `ScratchpadPersistence::{read_disk, write_disk_atomic, load_initial, mirror_sqlite_*}`；先 temp 后 rename，失败回退直写；`load_initial` 仅在 JSON 不存在时从 `global_scratchpad_drafts` 迁移并落 JSON（测试覆盖） |
| 新建/切换/重命名/删除/搜索过滤/实时编辑/防抖落盘 | 通过 | `create_note/select_note/begin_rename/rename_note/commit_rename/delete_note/edit_active_content`；`mark_dirty` 重置 `next_flush_due_ms = now+450ms`；`flush_if_due` 未到期返回 `NotDue`（测试验证 1500ms 不写、1650ms 单次合并写） |
| 外部磁盘改动冲突检测 + 「保留本地 / 重新加载磁盘」显式解决 | 通过（有边界缺口） | `DiskFingerprint(byte_len, sha256)`；`check_external_disk_change`：非 dirty 静默重载，dirty 置 `external_conflict`；`flush_now` 写前复核指纹，阻止静默覆盖；`resolve_external_conflict(KeepLocal/ReloadFromDisk)`；UI 横幅双按钮 + Esc overlay flag 同步；测试覆盖两条路径 |
| 送到主输入框（显式目标 `MutateDraft`）+ 3 路冲突弹窗 | **不通过（P1-1/P2）** | 目标显式、不自动发送、空输入框直填并移除草稿、非空输入框 3 路弹窗、`SaveCurrentAndReplace` 备份为草稿均实现且测试覆盖；但**替换未清除 annotations/references**（P1-1），且空草稿卡按钮未禁用（P2-8） |
| 引用到当前会话草稿（显式目标 `MutateDraft`） | 通过 | `build_quote_note_intent` 生成 `DraftAnnotation(target=scratchpad-note)`，`UpsertAnnotation` 指向显式 owner；无自动发送 |
| 弹窗 `overlays.scratchpad_conflict_open` 与 Esc 栈联动 | 通过 | `sync_conflict_overlay_flag` 同步 flag + `overlay_rev`；`DismissOverlay(ScratchpadConflict)` 清 `send_conflict` 并重新计算 `has_any_conflict_open()`（外部冲突仍存在时保持 flag=true，符合「必须显式二选一」语义） |
| 基线其它细节 | 见 P2 | `has_confirmed_slash` 恒为 false（NSH frozen 契约无 confirmed-slash 状态，跨域限制）；空草稿常驻列表/删除最后一个自动补建（与基线 0 草稿模型有差异，属设计取舍） |

### 2.3 关于 REVIEW_TASK 中「Scratchpad 划词暂存篮 / 批量导出 Markdown 兼容 `/nlm` / 有界容量」的说明

`REVIEW_TASK_R1.md` 第 1 条中的「Scratchpad 划词暂存篮：增删改排、批量导出/送入新会话 Markdown 格式（兼容 `/nlm`）、有界容量与持久/清理语义」与 `DISPATCH.md` 及 GPUI 基线不一致：基线 `crates/app/src/right_panel/scratchpad.rs` 与 `layout/scratchpad.rs` 实现的是 **WO-138 全局跨会话草稿纸**（独立草稿列表 + 3 路主输入框冲突），全仓基线无任何 `/nlm` / 划词暂存篮 / 批量导出 / 草稿数量上限实现（`rg -n "nlm|暂存篮|批量"` 基线 0 命中；仅 `MAX_IMAGES_PER_MESSAGE` 图片上限，NSH 已沿用）。本审查以 `DISPATCH.md` + 基线为准，未就该条判缺陷；建议 S 核对审查任务书模板是否串用了其它仓库/工单的描述，避免后续误判「有界容量」缺项（基线本身无草稿条数上限，仅每草稿图片数受 `MAX_IMAGES_PER_MESSAGE` 约束；`BtwManager` 与草稿列表的跨线程/跨条目累积与基线同构，见 P2-11）。

---

## 3. P1 缺陷（阻断，须修复后重审）

### P1-1 Scratchpad 送入/替换主输入框时未清除原有批注（annotations）与线程引用（references）

- 位置：
  - `crates/app-nsh/src/features/auxiliary/scratchpad.rs:544-593`（`ComposerContentSnapshot` 只存 `annotation_count` / `reference_count`，未保存 id/uri 列表）
  - `crates/app-nsh/src/features/auxiliary/scratchpad.rs:1412-1451`（`build_replace_composer_intents` 仅 `RemoveImage` / `RemoveFile` / `AttachImage` / `AttachFile` / `SetText`）
  - 触发路径：`request_send_note_to_composer`（`scratchpad.rs:1307-1324` 空输入框直填）、`resolve_send_conflict`（`scratchpad.rs:1330-1368` 的 `SaveCurrentAndReplace` / `DirectReplace`）、冲突弹窗文案（`scratchpad.rs:2914-2939`）
- 基线对照：`crates/app/src/layout/scratchpad.rs:550-625`
  - `apply_scratchpad_draft_into_main_composer` 调用 `replace_main_composer_pending_content(..., clear_annotations_and_refs = true)`；
  - 该函数在替换 images/files 时**逐个 `remove_draft_annotation`、逐个 `remove_draft_reference` 并清除 confirmed slash**（基线 `layout/scratchpad.rs:598-621`）。
- 缺陷表现：
  1. 主输入框含 quote/annotation 芯片或 thread reference 时，3 路弹窗会明确列出「N 条批注 · N 条引用」并提示「会替换当前待发送内容」，用户点「直接替换（丢弃当前输入框内容）」或「保存当前内容为草稿并替换」后，**这些批注/引用实际未被丢弃**，仍留在该 owner 的 draft 中并改挂到新草稿正文上；
  2. `SaveCurrentAndReplace` 备份的旧草稿（`apply_scratchpad_conflict_resolution`）只保存 text/images/files，不含批注/引用，导致旧批注既未随旧内容备份、也未按承诺丢弃，而是污染新草稿；随后用户发送时，这些无关引用/批注会随新正文进入模型上下文；
  3. 输入框原本只有 annotation/reference、text 为空时同样会触发 3 路弹窗（`is_empty` 为 false）；此时选择 `SaveCurrentAndReplace` 因 `has_savable_draft_content()==false` 不会把旧批注/引用保存进备份草稿，但它们仍残留并改挂到新草稿正文上，同样构成污染。
- 影响：数据正确性 / 出站消息污染；违反 1:1 基线，违反 UI 明确承诺。
- 建议修复（白名单内、最小改动）：
  - 扩展 `ComposerContentSnapshot`：`annotation_ids: Vec<String>`、`reference_uris: Vec<String>`（保留现有 count 字段用于文案），`capture_from_store` 从 `model.draft_annotations_for(owner)` / `draft_references_for(owner)` 采集（类型见 `dispatch.rs:2017-2029` 的 `RemoveReference(uri_or_id)` / `RemoveAnnotation(annotation_id)`）；
  - `build_replace_composer_intents` 增加 `clear_annotations_and_refs: bool` 参数（或拆 `build_replace_composer_intents` 与 `build_clear_composer_intents`）：Scratchpad 送入/冲突替换传 `true`，先发 `RemoveAnnotation` / `RemoveReference` 再 attach/SetText；`save_composer_to_scratchpad` 清空输入框时保持基线语义 `false`；
  - 补充测试：构造含 1 条 annotation + 1 条 reference 的非空输入框，分别覆盖 `ApplyDirectly` 不可能（非空必弹窗）、`DirectReplace`、`SaveCurrentAndReplace`，断言替换后该 owner 的 annotations/references 为空、新正文/附件正确、备份草稿包含旧正文。

### P1-2 `save_composer_to_scratchpad` 丢弃 `flush_now` 结果：外部冲突/写盘失败时仍清空主输入框并报「已保存」

- 位置：`crates/app-nsh/src/features/auxiliary/mod.rs:319-362`（关键行 `:342` `let _ = guard.scratchpad.flush_now(now_epoch_ms());`，`:357` 清空输入框，`:360` 成功 Toast）
- 缺陷表现：
  - `save_composer_snapshot` 必然 `mark_dirty`，随后 `flush_now` 的可能结果有 `Saved` / `ExternalConflictDetected` / `Error`；
  - 当 `flush_now` 返回 `ExternalConflictDetected`（另一进程/编辑器已改 `scratchpad_notes.json`，正是本工单新增并重点测试的冲突场景）或 `Error`（只读目录/磁盘满/序列化失败）时，代码不区分结果，仍：
    1. 派发 `build_replace_composer_intents(&target, &composer, &empty_draft)` 清空主输入框；
    2. 弹 `Success`「已保存到全局草稿纸」；
    3. 不调用 `sync_conflict_overlay_flag`（本轮冲突不会立即挂到 Esc/overlay 状态，仅靠下一次渲染 `render_scratchpad_panel` 的 `check_external_disk_change` 补挂）。
  - 结果：磁盘上并没有用户输入框内容的落盘版本（只在内存 `notes` 中）；若用户随后退出应用（无关闭前 scratchpad flush 钩子）或在冲突横幅选择「重新加载磁盘」，已被清空的主输入框正文不可恢复 → 数据丢失，且用户当时收到的是虚假成功提示。
- 影响：用户数据丢失风险 + 误导性成功提示；直接落在本工单新增的「外部改动冲突」契约上。
- 建议修复：
  - 根据 `flush_now` 结果分支：
    - `Saved{..}` → 清空输入框 + 成功 Toast + `sync_conflict_overlay_flag(false)`；
    - `ExternalConflictDetected` → **不清空输入框**（或明确提示并保留文本），`sync_conflict_overlay_flag(ui, has_any_conflict_open())`，弹 `Warning`「检测到磁盘外部修改，待处理后再保存」；
    - `Error(err)` → 不清空输入框，弹 `Error(err)`（可保留内存 note 供「重试保存」，但不得宣称已保存）；
    - `NotDue`（理论上不会发生，`save_composer_snapshot` 已置 dirty）→ 保守不清空。
  - 可选加强：把「保存当前输入框到草稿纸」改为先校验 `check_external_disk_change` 再插入并落盘，落盘失败时回滚刚插入的 note（`notes.remove`）以保持「成功才清空」原子语义；
  - 补充测试：预置外部磁盘修改 + 主输入框非空 → 触发 `save_composer_to_scratchpad`，断言主输入框文本未清空、无 Success Toast、`external_conflict` 与 `overlays.scratchpad_conflict_open` 均为 true。

---

## 4. P2 缺陷与改进建议（非阻断，建议同轮或后续处理）

| # | 位置 | 问题 | 建议 |
| --- | --- | --- | --- |
| P2-1 | `scratchpad.rs:1200-1232`（`flush_now`） | `last_synced_fingerprint == None` 时（首次运行无 JSON、也未走 SQLite 迁移）跳过写前冲突校验：若运行期间外部创建了 `scratchpad_notes.json` 且本地 dirty，`flush_now` 直接覆盖，违背「阻止静默覆盖外部修改」。`check_external_disk_change` 在渲染/打开时能发现，但后台定时 flush 可绕过 | 在 `Ok(Some(disk))` 且 `last_synced_fingerprint.is_none()` 且 `dirty` 时也视为冲突（或记录初始指纹）；补对应单测 |
| P2-2 | `scratchpad.rs:1173-1182`（`check_external_disk_change` 非 dirty 重载） | 外部把 `notes` 写成空数组时，本地 `notes` 被置空且不补默认草稿（`load_initial:813` 与 `resolve_external_conflict:1288` 都会补建），`active_note()` 变 None，编辑器标题回退「未命名草稿」且列表为空，与「至少一条可编辑草稿」不变式不一致 | 重载后若 `notes.is_empty()` 按另外两处相同逻辑补建 fresh note（不立即落盘或标 dirty 均可） |
| P2-3 | `scratchpad.rs:579-591`（`capture_from_store`）+ `apply_send_conflict_choice:3056-3069` | ① `capture_from_store` 固定读「当前活动」owner，而 `ScratchpadSendConflictState.target` 是发送时冻结的显式目标；若弹窗期间活动会话变化（键盘/外部事件），`resolve_send_conflict` 会拿新活动会话的内容作为「当前输入框内容」去保存/计算旧目标，并派发针对旧目标的 `RemoveImage/RemoveFile`；② `has_confirmed_slash` 恒 false（NSH frozen 契约无 confirmed-slash 状态；跨域限制），输入框仅有已确认斜杠命令时 `is_empty` 可能误判为空 | 给 `capture_from_store` 增加显式 `DraftTarget`/owner 参数（或 `capture_for_target`），冲突解决时按 `conflict.target` 捕获；`has_confirmed_slash` 待 208 提供 store 投影后接入（注释标注跨域待办） |
| P2-4 | `btw.rs:930-945,983-995`（`submit_follow_up` / `retry_explain`） | `workspace_path`/`model_id` 取自 `model.active_display_thread()` 而非会话冻结的 `owner` 对应线程/工作区；正常 UI 因展示 key 跟随 active scope 不会触发，但配合 P2-6 或外部显式 `owner_key` 调用时会把当前线程的 workspace/model 传给原会话 thread_id | 从 `sess.owner` 解析来源 workspace/model（或至少在 `sess.owner.storage_key() != active_scope.storage_key()` 时回退 `None`），保持与回插目标同等严谨的来源隔离 |
| P2-5 | `mod.rs:186`、`btw.rs:665`（`pending_selection`） | 全局单槽未按 owner scope 键控：207 若在会话 A 中写入后用户切到 B 再按 `B` 键，划词会被塞入 B 的队列（target_item_id 属 A，跳转失效） | 按 `storage_key` 存 `HashMap<String, BtwSelectionInput>`，或约定 207 一律走 `enqueue_btw_selection` 即时派发；并在文档注明 fallback 仅作兜底 |
| P2-6 | `btw.rs:1343-1349`（`render_btw_view` 动态订阅） | 只订阅 `aux_rev/active_thread/theme_mode/local_rev`；`ActiveThreadSignal` 对「本地空白新会话」与「远端新会话草稿」均为 `default()`，在两种空白态之间切换（或不同 host 的 remote-new 草稿之间切换）时 `active_thread.set(equal)` 不触发通知 → `/btw` 面板可能保留旧 scope 渲染结果，闭包捕获的 `active_scope` 过期 | 动态闭包同时订阅 `composer_rev` 与 `workspace_rev`（切会话时均 bump），或从 store 派生一个覆盖 `remote_new_thread_draft` 的 revision；补相应测试（reducer 级切换后重渲染） |
| P2-7 | `btw.rs:2879-2896`、`scratchpad.rs:1530-1547`（`open_*_route_on_store`） | 直接改 `layout.right_panel_tab` + `open_right_panel_with_intent`，绕过了 frozen `UiIntent::OpenRightRoute` 的副作用：不关闭窄屏 `narrow_sidebar_drawer_open`、不触发 `LibraryInspector` 页面失效（`P2-07`）、不置 `dirty.workspace` | 优先通过 `FeatureCtx::dispatch(UiIntent::OpenRightRoute(route))` 打开（再 bump `aux_rev`）；若必须复用 `ui` 直改，则补齐上述三项副作用以保持与 dispatch 一致 |
| P2-8 | `scratchpad.rs:2661-2685`（列表卡「送到主输入框」/「引用」） | 空草稿（含首次启动自动种子「草稿 1」）在列表卡上发送/引用按钮仍可点：发送会把空内容经 `ApplyDirectly` 移除并再生成一个新的空白「草稿 1」并提示「已送入主输入框」（非空输入框则弹 3 路冲突可把主输入框替换为空内容）；引用则静默 no-op 无提示。基线因只有保存后的非空草稿不会出现空条目，且编辑器侧按钮已按 `editor_has_content` 禁用 | 列表卡与编辑器一致：`note.is_empty()` 时禁用（opacity + 不挂 on_press）或在列表过滤掉空草稿；补测试 |
| P2-9 | `scratchpad.rs:873-886`（`select_note`）、`scratchpad.rs:962-990`（`delete_note`）、`scratchpad.rs:148-170`（建/改排序） | `select_note` 修改 `active_note_id` 不 `mark_dirty`，重启后当前选中草稿丢失；编辑/重命名不置顶（基线更新草稿会 `insert(0)` 置于最新，DB 顺序按 `updated_at_ms DESC`）；`create_note` 用 `notes.len()+1` 命名，删除后再建可能出现重名「草稿 3」 | `select_note` 也可在 `flush` 时随快照落盘（不必标 dirty，可在下次任意落盘/重命名时顺带持久化）；更新动作把 note 移到列表顶；命名改用递增计数避免重名 |
| P2-10 | `scratchpad.rs:1470-1487`（`sync_conflict_overlay_flag`）、`mod.rs:452-475`（`render_scratchpad_panel`） | 渲染路径内执行磁盘读取（`check_external_disk_change`）与 overlay flag 写入（signal 写）；`flush_now` 的 mirror SQLite（`WorkbenchDb::open` + upsert）在 UI/引擎线程每 450ms 防抖落盘时同步打开 SQLite 连接 | 磁盘外部检查可降频（如打开面板/手动保存/定时 1-2s 而非依赖父级渲染）；SQLite mirror 可只在首次迁移后停用或移到异步/合并批次，避免输入期间主线程磁盘+DB I/O |
| P2-11 | `mod.rs:70-99`、`btw.rs:655-705`、`scratchpad.rs:760-800` | 内存累积：`BtwManager.sessions/queues` 按访问过的 thread 永久保留（仅 `close_and_clear` 清理）；`queues` 删空后仍留空 Vec；`ScratchpadManager.notes` 无条数上限（与基线同构，但 `render_scratchpad_view` 每次渲染 clone 全部 notes 且 `matches_query` 每次 `to_global_draft()` clone 附件）；`render_scratchpad_panel` 每次渲染 `read_disk` 读全文件算 sha256 | 与基线对齐可接受，但建议：`remove_queue_item` 清空时移除 key；草稿列表按需惰性克隆/搜索预转小写；`check_external_disk_change` 加节流 |
| P2-12 | `mod.rs:295-306`（`insert_btw_conclusion_text`）、`mod.rs:394-405`（`reload_scratchpad_from_disk`） | `insert_btw_conclusion_text` 无可用结论时静默返回 true（cite 路径有 `Info` 提示）；`reload_scratchpad_from_disk` 即使无冲突（`resolve_external_conflict` 返回 `Ok(NotDue)`）也无条件提示「已重新加载磁盘草稿内容」 | 与 cite 对齐补 `Info` Toast；无冲突时不弹假成功提示（根据返回值分支） |
| P2-13 | `scratchpad.rs:695`（`unreachable!()`） | 生产代码含 `unreachable!()`（虽有前置 return 守卫） | 改为 `ScratchpadConflictResolution::Cancel => return None` 分支或合并到 match 内部，避免 panic 宏出现在生产路径 |
| P2-14 | `scratchpad.rs:1110-1150`（`ingest_paste_event`/`decode_file_uri_to_path`） | 粘贴非图片文件 `ingest_image_bytes` 失败时无任何错误反馈（`Mapping` 只处理 attach 失败）；`decode_file_uri_to_path` 仅解码 `%20`，未处理 `%23`、`%E4...` 等百分号转义及 UNC/非本地 `file://host/...` | 失败时汇总 `err_msg` 提示；使用完整百分号解码（无外部依赖可手写 hex 解码）并拒绝非本机 authority |
| P2-15 | `btw.rs:705-710,2155,2454` | `pinned_view_owner_key` 仅被置 `None` 从未设 `Some`，`displayed_owner_key` 的 pinned 分支与「归属原会话」横幅（`switched_away_from_origin`，因 session key 恒等于 owner.storage_key 而恒 false）均为不可达死代码；`BtwOwnerScope::matches_identity`、`BtwQueueItem::to_jump_annotation` 亦未使用 | 删除死字段/死分支，或在需要「切走后仍可回看原会话」时实现 pin 入口并补测试（当前与基线「session 随 active 切换」一致，删除更利于维护） |
| P2-16 | `scratchpad.rs:3219-3290`（防抖定时器） | 防抖 `set_timeout` 在无优雅关闭 flush 钩子时，若用户编辑后 450ms 内退出，最后一段编辑丢失（基线为显式保存，NSH 属增强而非回归；但 `flush_all_dirty_drafts` 不覆盖 scratchpad） | 可在 `save_composer_to_scratchpad` 同层提供显式 flush 动作（已有 `flush_scratchpad` custom action），并建议 S 接线窗口隐藏/退出前调用 `flush_scratchpad`；或在面板卸载/切走时主动 `flush_now` |
| P2-17 | 测试缺口 | 未覆盖：follow-up/retry/stop/close_and_clear 状态机与 Cancel 派发；实际 `CoreEvent` 错 `thread_id` 经 observer 被丢弃（目前仅直接调 `handle_delta_with_host` 验证错 thread，reducer/observer 路径仅正确值）；`DirectReplace` 分支；`SaveCurrentAndReplace`/`DirectReplace` 清理 annotations/references（P1-1 回归测试）；`save_composer_to_scratchpad` 失败路径（P1-2）；空草稿发送；`check_external_disk_change` 非 dirty 重载空 notes；调色板命令注册 | 随 P1/P2 修复补齐定向单测（均为纯内存/临时目录，无需 OS UI） |

---

## 5. 单元测试覆盖评估（`features/auxiliary/tests.rs`）

已覆盖且断言扎实：
1. `btw_verifies_request_id_and_session_identity_and_drops_late_or_wrong_replies`：错误 thread、冒充 host、未知 request_id、跨会话有效回包仅落 owner A 不污染 B/远端同名 tid、新请求覆盖旧请求后迟到 delta/finished 被丢弃、正常 finished 收敛（强）。
2. `btw_cite_and_insert_after_switching_threads_writes_strictly_to_origin_target`：经真实 `reduce` → `EventObserver` 派发 delta/finished，切到 B 后 cite+insert 仅写 A、B 草稿保持原值（强）。
3. `btw_origin_local_new_thread_uses_explicit_empty_target_and_never_writes_active_thread`：断言 `target_owner == Some("")` 且不写新切换的已存在会话（强）。
4. `btw_remote_origin_citation_never_writes_local_thread_with_same_thread_id`：远端/本地同名 tid 隔离（强）。
5. `install_handles_send_to_btw_selection_action_and_opens_btw_route`：`TriggerSelectionAction(SendToBtw)` → 路由切换、面板打开、清除 selection flag、入队且零请求（好；未覆盖面回退路径，见 P2-17）。
6. `scratchpad_crud_debounced_save_and_independent_persistence_roundtrip`：CRUD、防抖窗口内不写/到期合并单写、重启往返（强）。
7. `scratchpad_external_disk_conflict_detects_and_resolves_both_keep_local_and_reload`：外部改写 → `ExternalConflictDetected` 且磁盘未被覆盖；`KeepLocal` 覆写成功、`ReloadFromDisk` 采用磁盘（强）。
8. `scratchpad_send_and_quote_use_explicit_draft_target_and_handle_three_way_conflict`：显式目标引用、非空输入框弹冲突、Esc 取消不改输入框、`SaveCurrentAndReplace` 后新正文/附件到位且旧正文保存为草稿（好；仅用纯文本输入框，未覆盖批注/引用清理 → 漏掉 P1-1；`DirectReplace` 未测）。
9. `scratchpad_migrates_legacy_sqlite_drafts_on_first_load`：旧 SQLite 迁移落 JSON（好）。
10. `auxiliary_domain_has_zero_sub_15px_ui_font_sizes_and_zero_raw_token_subscriptions`：静态扫描禁 `fonts.meta()/caption()/micro_label()/engine_badge()`、逐字面量校验 `text_size(px(n)) >= 15.0`、禁 `StreamTextDelta`（好；注意变长表达式 `px(theme.typo...max(...))` 会被跳过，需人工复核——本次已人工确认全部 clamp 到 15）。

结论：核心契约（隔离、原目标、持久化、外部冲突、字号）测试到位；但 P1-1/P1-2 恰好落在测试未覆盖的分支（批注/引用存在时的替换、保存落盘失败/冲突），修复时须补回归测试。

---

## 6. 逐文件审查摘要

- `mod.rs`（480 行）：`AuxController` + thread-local `Weak` registry（地址 key + 强引用存活校验，无环、可随 UiStore 释放）、`install/install_with_persistence` 注册 observer（`aux-212`）、intent handler（`SendToBtw` / `DismissOverlay(ScratchpadConflict)` / `Custom{domain:"aux-212"}`）、3 条调色板命令；`handle_aux_intent` 各分支 borrow 作用域正确（emit/dispatch 前均已释放 `ctrl` 借用）；`LiveAuxSlotPort` 完整。缺陷：P1-2、P2-10/12。
- `btw.rs`（2895 行）：`BtwOwnerScope` 合成 key（`local::tid` / `remote::host::tid`）与显式 `DraftTarget` 对齐 `active_composer_draft_key`；`BtwSessionState` 与基线逐字段一致；`BtwManager` 严格 in-flight map + 取消/覆盖/停止/关闭清理；快照与 prompt 复用 core；渲染全部 `font_px>=15`，输入框 composition 守卫、`on_submit` 防 IME 误触发；引用/插入用冻结 origin target。缺陷/备注：P1-1 不涉及；P2-4/5/6/7/15。
- `scratchpad.rs`（3095 行）：`ScratchpadNote`/`ScratchpadDiskSnapshot`/`DiskFingerprint`/`ScratchpadPersistence`（原子写、指纹、迁移、SQLite mirror）；`ScratchpadManager` 状态机（新建/切换/重命名/删除/实时编辑/防抖/外部冲突双向解决/3 路发送冲突/引用）；UI 无 <15px、无模型控件、`overlay()` 顶层弹窗、粘贴/文件选择附件、IME composition 守卫。缺陷：P1-1、P1-2（调用方）、P2-1/2/3/8/9/10/11/13/14。
- `tests.rs`（1061 行）：10 个测试覆盖上述核心行为；测试用 `with_reactive_runtime` 进入 NSH 响应式 runtime 并 `create_root`/`dispose`，临时目录按 pid+原子序号隔离并清理。缺口见 P2-17。

---

## 7. 建议的最小修复清单（供施工方返修）

1. **P1-1**：`ComposerContentSnapshot` 增加 `annotation_ids` / `reference_uris`；`build_replace_composer_intents` 增加 `clear_annotations_and_refs` 开关并在 Scratchpad 送入/冲突替换路径发 `RemoveAnnotation` / `RemoveReference`（`save_composer_to_scratchpad` 保持 `false`）；补 DirectReplace + SaveCurrentAndReplace 含批注/引用的回归测试。
2. **P1-2**：`mod.rs::handle_custom_aux_action("save_composer_to_scratchpad")` 按 `flush_now` 结果分支，仅 `Saved` 时清空输入框并报成功；冲突/错误时保留输入框文本、同步 `sync_conflict_overlay_flag` 并弹 Warning/Error；补外部磁盘改写场景测试。
3. 建议同轮处理：P2-1（无指纹时的外部文件覆盖）、P2-3（显式 target 捕获）、P2-8（空草稿按钮禁用/不列出）、P2-6（`/btw` 动态订阅 `composer_rev`）、P2-7（改走 `OpenRightRoute`）、P2-17（测试补齐）。
4. 返修后请重新提交干净 commit 并回报新 HEAD SHA；本轮发现均可在 `crates/app-nsh/src/features/auxiliary/**` 白名单内闭环，无需触碰任何冻结父文件。

---

## 8. 声明

- 本次审查严格只读，未修改任何业务源码，未运行 `cargo` / `rustc`。
- 编译与测试通过事实来源于 `REVIEW_TASK_R1.md` 中 S 的串行核验记录，本报告未独立复跑。
- 机读裁决：`REVIEW 212 b5febd5a1414fef349fba45f2588748158c54fa0 request_changes`
