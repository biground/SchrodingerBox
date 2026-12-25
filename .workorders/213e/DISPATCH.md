# 派工任务书：`213e` — `F-Wave2B` R1 辅助面板与输入区队列全量闭环（`features/auxiliary/**` + `features/composer/**`）

- **基线与工作树**：切自 `213b` 合入后的 `feat/nsh-migration` HEAD；专属隔离工作树 `wo__213e-wave2b-aux-composer-closure`（分支 `wo/213e-wave2b-aux-composer-closure`）。
- **严格可写白名单（与其他两路 `213c`/`213d` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/auxiliary/**`
  2. `crates/app-nsh/src/features/composer/**`
  - **严禁**修改其他任何目录（包括 `contracts/`、`store/`、`bridge/`、`shell/`、`features/{sidebar,transcript,cards,message_extras,workspace,commands}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**；只允许 `rustfmt --edition 2024 --check` 与 `git`；严禁调用交互提问工具；
  - 生产代码严禁出现 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`。

---

## 必须 100% 闭环的 6 项 P1 + 1 项 P2（对照 `.workorders/F-Wave2B/AUDIT_REPORT_R1.md`）

### 1. P1-01（208 侧：`composer/{preflight,state,queue}.rs`）— 队列项预检身份登记 + 多 owner / 队列并发等待槽隔离
- 将 `composer/state.rs:180` 的单一 `pending_preflight_submit: Option<PendingSubmitSnapshot>` 升级为按 `PendingPreflightKey { draft_key: String, source_queue_id: Option<String> }`（或 `BTreeMap<u64, PendingSubmitSnapshot>` 按 `request_id` 索引并按 `(draft_key, source_queue_id)` 替换同键旧槽）支持多 owner / 实时草稿与队列项同时等待预检而互不覆盖！
- 在 `composer/preflight.rs` 发起预检前，使用 `213b` 在 `UiStore` 新增的 `ui.register_preflight_context(PreflightRequestContext { request_id, draft_key, draft_version, queue_item_id: source_queue_id.clone(), annotations_fingerprint })` 登记请求上下文，并在终态（`Ready`/发送完成、`StaleLocked`、`Blocked`、队列暂停/停止/移除、取消）通过 `ui.remove_preflight_context(request_id)` 及时清理；
- 收到 `PreflightRevalidateNotice` 时，按 `notice.request_id`（及 `draft_key`/`draft_version`）精确命中对应的 `PendingSubmitSnapshot`：
  - 若该队列项已被暂停、停止或从队列移除，立即丢弃并清槽，绝不误发；
  - 若同时含消息缺页 + Diff 异步校验，先到达的槽触发续验后另一槽仍等待时继续保持等待直至双槽均 `Ready` 或任一槽进入终态（`StaleLocked` / `Blocked`），保证有效项恰好发送一次、失效项零发送且有明确终态！

### 2. P1-02（212 侧：`auxiliary/{btw,scratchpad}.rs`）— 合成引用常量与 `contracts/ports.rs` 对齐
- 将 `auxiliary/btw.rs`（`SYNTHETIC_QUOTE_BTW_CONCLUSION`）与 `auxiliary/scratchpad.rs`（`SYNTHETIC_QUOTE_SCRATCHPAD_NOTE`）的 target item ID 统一引用 `213b` 在 `contracts/ports.rs` 导出的常量，确保附带非空 `id`、有效 `source_start < source_end` 与非空 `quote`，与 `210` 的 `is_known_synthetic_quote_annotation` 100% 一致。

### 3. P1-04（212 侧：`auxiliary/{mod,btw}.rs`）— 单消费者统一接收 `ACTION_ENQUEUE_BTW_SELECTION`，彻底移除回退最后一条消息
- **彻底删除 `extract_fallback_selection_from_active_thread` 回退逻辑！** 无真实选区时按 B 键绝不猜测或收集最后一条消息正文，仅打开 `/btw` 队列并给出明确提示；
- 移除 `auxiliary/mod.rs` 对裸 `UiIntent::TriggerSelectionAction(UnfocusedSelectionAction::SendToBtw)` 的盲目回退收集（若 `207` 已处理选区并发出 `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION`，则由 `212` 仅在此单入口入队一次，避免双消费；若 `TriggerSelectionAction(SendToBtw)` 到达时确实无任何选区，仅打开旁白面板队列而不臆造选区）；
- 在 `auxiliary/mod.rs` 的 intent handler 中同时消费 `domain == ACTION_DOMAIN_AUXILIARY` + `action == ACTION_ENQUEUE_BTW_SELECTION`（通过 `BtwSelectionPayload::decode` 解析，同时兼容旧 `aux-212 / enqueue_btw_selection` JSON 格式），按载荷中准确的 `(host_id, shared_workspace_id, thread_id, item_id, item_seq, start_utf16, end_utf16, selected_text)` 入队一次并打开 `/btw` 队列（绝不在用户主动发问前自动发起旁白或主会话请求！）。

### 4. P1-08（212 侧：`auxiliary/{mod,scratchpad}.rs`）— 草稿纸 450ms 防抖保存改挂稳定长生命周期 Owner
- 参照 `features/commands/palette.rs:1230` 模式：在 `AuxController`（挂载外层持久作用域）保存稳定 `save_owner: Option<Owner>`；
- `schedule_debounced_scratchpad_flush` 在该稳定 Owner 作用域内调用 `set_timeout(Duration::from_millis(delay_ms), ...)`，绝不依附于会被 `local_rev` 重绘销毁的内层 `dynamic` 输入回调 Owner！
- 保留 `edit_revision` 版本核对（仅最新修订真正落盘），并在 `AuxController` 卸载/窗口关闭前安全兜底或取消，确保输入后静置 450ms 必然写入磁盘、不再因重绘取消而长期滞留 `dirty`。

### 5. P1-11（`composer/{mod,slash,dock}.rs` + `auxiliary/scratchpad.rs`）— 草稿纸替换完整识别并清理已确认斜杠命令 + 明确告知不可持久化的批注/引用
- **208 侧（`composer/{mod,slash}.rs`）**：实现 `213b` 在 `contracts/ports.rs` 定义的 `ComposerDraftBridgePort` 并在 `composer::install(cx)` 中调用 `cx.set_composer_draft_bridge(...)` 注册：
  - `snapshot_for(ui, draft_key)` 返回真实的 `has_confirmed_slash`、`confirmed_slash_label`、`has_config_override`；
  - `clear_extras_for(ui, draft_key)` 精确清除该 `draft_key` 对应的 `confirmed_slash_by_draft`（及相关临时命令覆盖）并触发 `runtime.bump_local()`！
- **212 侧（`auxiliary/scratchpad.rs`）**：
  - 构建目标草稿冲突快照时，通过 `cx.composer_extra_snapshot(&draft_key)`（或 `cx.store.composer_extra_snapshot(&draft_key)`）获取真实 `has_confirmed_slash`（彻底移除写死的 `has_confirmed_slash: false`！），使「仅已确认斜杠命令」「仅批注」「仅引用」「混合附件」均正确触发冲突确认弹窗；
  - 执行替换（无论直接替换还是先保存再替换）时，除更新模型草稿外，必须调用 `cx.clear_composer_extras(&draft_key)` 清理该目标的旧已确认斜杠命令，确保旧命令不会残留混入新正文；
  - 「保存当前内容为草稿并替换（推荐）」路径：
    - 若当前草稿包含批注或引用（草稿纸文件结构暂不持久化批注/引用锚点），在冲突确认弹窗文案中**明确说明**「已确认命令、批注与引用无法转存到草稿纸，替换后将被移除」（若仅有正文/图片/文件则正常保存，若仅有批注/引用/命令则如实告知仅替换或仅保存可持久部分），避免用户误以为全部已保存！
    - 弹窗期间若活动会话切换或用户取消，完整保全原目标草稿与原笔记不变。

### 6. P1-12（212 + 208 侧：`auxiliary/mod.rs` + `composer/mod.rs`）— 让 3 个 `aux.*` 命令 + 3 个 Composer 菜单动作真正可执行
- **212 侧（`auxiliary/mod.rs`）**：将 3 个注册命令（`aux.open_btw`、`aux.open_scratchpad`、`aux.save_composer_to_scratchpad`）升级为 `cx.ports.palette_commands.register_with_handler(spec, ...)` 绑定真实执行逻辑（同时在 `intent_handler` 中兼容 `domain == "palette"` 且 `action.starts_with("aux.")`）；
- **208 侧（`composer/mod.rs`）**：在 `domain == "composer"` 的 intent handler 中补齐消费：
  - `"open_model_picker"` → 打开 `ComposerPopoverKind::Model`（并刷新浮层）；
  - `"open_thinking_picker"` → 打开 `ComposerPopoverKind::Thinking`；
  - `"open_agy_mode_picker"` → 本地 agy 会话打开对应权限/模式浮层，非本地 agy 提示清晰 Toast；
  - `"focus_input"` → 聚焦主输入框 `focus_handle`。

### 7. P1-15（212 侧：`auxiliary/{mod,btw,scratchpad}.rs`）— 旁白流式增量请求级局部刷新，零整域重建
- 将 `AuxController` 的单一 `local_rev` 拆分为互不干扰的细粒度信号：
  - `btw_structure_rev: Signal<u64>`（仅在队列增删、新开问答、回合结束、模式/会话切换等结构变更时递增）；
  - `btw_stream_rev: Signal<u64>`（或按 `request_id` 细分的流式文本信号，供当前流式回答文本叶节点单独订阅）；
  - `scratchpad_rev: Signal<u64>`（仅在草稿纸自身编辑、切换、搜索、冲突、保存完成时递增）；
- 在 `CoreEventObserver` 处理 `CoreEvent::BtwExplainDelta` 时，**仅更新该请求的流式内容并递增 `btw_stream_rev`**（绝不递增 `btw_structure_rev` 或 `scratchpad_rev`！）；
- 在 `btw.rs` 中：外层列表仅订阅 `btw_structure_rev` 与 `aux_rev`（注：`213b` 已确保 `BtwExplainDelta` 不再递增 `aux_rev`！），仅活跃流式回答的正文展示叶节点内层 `dynamic` 订阅 `btw_stream_rev` 与 `store.signals.btw_stream_rev`；
- 在 `scratchpad.rs` 中：`render_scratchpad_view` 仅订阅 `scratchpad_rev`、`theme_mode`、`overlay_rev`（绝不订阅 `btw_stream_rev`！），确保旁白长文本流式输出期间，草稿纸、历史旁白消息与无关面板重建次数严格为 **0**！

### 8. P2-01（208 侧：`composer/preflight.rs`）— 移除重复补页发起方，保留有界终态
- 移除 `composer/preflight.rs:200–218` 在收到 `NeedPage` 后二次发起相同游标 `LoadOlderTranscript` 的重复代码（由 `210` 作为唯一补页发起方与预算管理者，避免 `bridge/dispatch.rs` 递增代次挤掉在途请求）；
- 确保 `PreflightRevalidateNotice` 到达后若 `210` 返回 `Blocked` / `StaleLocked` / `Ready`，`208` 立即清槽并收敛到明确终态。

---

## 单元测试要求（写入 `features/auxiliary/tests.rs` 与 `features/composer/tests.rs`）
1. **P1-01 & P2-01**：多 owner / 实时草稿与队列项并发等待预检互不覆盖；队列项登记 `PreflightRequestContext` 并在暂停/停止/移除/完成后清理；`NeedPage` 不重复发二次 `LoadOlderTranscript`；
2. **P1-02**：`btw-conclusion` 与 `scratchpad-note` 通过 `is_known_synthetic_quote_annotation` 校验；
3. **P1-04**：旧消息 A 选区经 `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION` 精确入队 A（不收集尾部消息 B）；无选区按 B 键不收集任何消息正文，不自动发问；
4. **P1-08**：防抖保存定时器在独立稳定 Owner 下不因编辑回调重绘而丢失，版本过期的旧定时器不误写；
5. **P1-11**：覆盖仅已确认斜杠命令、仅批注、仅引用、混合附件、弹窗期间切会话与取消；断言替换后 `confirmed_slash_by_draft` 清空，不可持久化字段在确认前有明确说明；
6. **P1-12**：3 个 `aux.*` 命令经 `palette_commands.execute` 生效；`open_model_picker`/`open_thinking_picker`/`open_agy_mode_picker`/`focus_input` 正确打开对应浮层/聚焦；
7. **P1-15**：连续推送 50 次 `CoreEvent::BtwExplainDelta`，用计数器断言 `scratchpad_rev` 与 `btw_structure_rev` 递增次数严格为 `0`，仅 `btw_stream_rev` 递增！

## 交付要求
- `rustfmt --edition 2024 --check` 覆盖全部修改文件 `exit=0`；
- `git diff --name-only <base>..HEAD` 严格仅含白名单文件，`git status --short` 干净；
- 严禁运行 `cargo` / `rustc`；提交至 `wo/213e-wave2b-aux-composer-closure` 并回报 HEAD SHA 与逐条验证摘要。
