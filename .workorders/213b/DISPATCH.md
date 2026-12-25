# 派工任务书：`213b` — `F-Wave2B` R1 共享父层契约 + 213/209/206 阻断项闭环

- **基线与工作树**：切自 `feat/nsh-migration @ b818ff95d60a5b9d1cc5be3dc422cbd68f3071fb`；工作树 `D:/WorkSpace/Everything/gpui-harness-workbench.worktrees/wo__213b-wave2b-parent-closure`（分支 `wo/213b-wave2b-parent-closure`）。
- **严格可写白名单（其他任何目录严禁修改）**：
  1. `crates/app-nsh/src/contracts/ports.rs`
  2. `crates/app-nsh/src/store/mod.rs`
  3. `crates/app-nsh/src/store/signals.rs`
  4. `crates/app-nsh/src/bridge/dispatch.rs`
  5. `crates/app-nsh/src/bridge/reducer.rs`
  6. `crates/app-nsh/src/shell/layout.rs`
  7. `crates/app-nsh/src/features/commands/**`
  8. `crates/app-nsh/src/features/sidebar/**`
  9. `crates/app-nsh/src/features/cards/**`
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**（编译与单测由主监督 S 统一串行执行）；允许 `rustfmt --edition 2024 --check` 与 `git`；严禁调用交互提问工具。
  - **100% 向下兼容 Wave 2C（`214`/`215`/`216`）与现有 `207`/`208`/`210`/`211`/`212` 代码**：**严禁修改任何现有公开结构体的已有字段名/类型或删除已有字段/公开导出**（包括 `PaletteCommandSpec`、`PreflightReviewRequest`、`PreflightRevalidateNotice`、`SendDraftPayload`、`UiIntent` 现有变体、`TransientState` 现有字段、`DirtyFlags` 现有字段、`AppSignals` 现有字段）；只允许**新增**常量、辅助结构体、函数、`#[derive(Default)]` 字段、新 trait/port 方法。
  - **禁止在生产代码引入 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`**（顺手消除 `features/commands/palette.rs:1424` 的 `unreachable!()`）。

---

## 一、为下游三路并发（`213c`/`213d`/`213e`）一次性固化 5 组共享契约

### 1.1 P1-02 共享合成引用常量与校验器（`contracts/ports.rs`）
- 导出以下标准常量与函数：
  - `pub const SYNTHETIC_QUOTE_BTW_CONCLUSION: &str = "btw-conclusion";`
  - `pub const SYNTHETIC_QUOTE_BTW_CONCLUSION_LEGACY: &str = "workbench-btw-conclusion";`
  - `pub const SYNTHETIC_QUOTE_SCRATCHPAD_NOTE: &str = "scratchpad-note";`
  - `pub fn is_known_synthetic_quote_annotation(ann: &DraftAnnotation) -> bool`：
    - 仅当 `ann.target_item_id` 为 `SYNTHETIC_QUOTE_BTW_CONCLUSION`、`SYNTHETIC_QUOTE_BTW_CONCLUSION_LEGACY`、`SYNTHETIC_QUOTE_SCRATCHPAD_NOTE` 或以 `file-preview:` / `workbench-file-preview|` 开头（核对 `workbench_core::model::parse_file_preview_annotation_target(&ann.target_item_id).is_some()`），且 `ann.id` 非空、`ann.source_start < ann.source_end`、`!ann.quote.trim().is_empty()`、且 `ann.all_spans()` 每一段都合法时返回 `true`；
    - 对任意未知 `target_item_id` 严格返回 `false`，绝不放行真实损坏的消息批注！

### 1.2 P1-04 & P1-06 共享 `UiIntent::Custom` 结构体与编解码（`contracts/ports.rs`）
- **P1-04（207/210 -> 212 选区送入旁白）**：
  - `pub const ACTION_DOMAIN_AUXILIARY: &str = "auxiliary";`
  - `pub const ACTION_ENQUEUE_BTW_SELECTION: &str = "enqueue_btw_selection";`
  - `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)] pub struct BtwSelectionPayload { pub host_id: Option<String>, pub shared_workspace_id: Option<String>, pub thread_id: Option<String>, pub item_id: String, pub item_seq: Option<i64>, pub start_utf16: usize, pub end_utf16: usize, pub selected_text: String }`
  - 提供 `encode(&self) -> Option<String>`（`serde_json::to_string(self).ok()`）与 `decode(raw: &str) -> Option<Self>`（`serde_json::from_str(raw).ok()`）。
- **P1-06（207 Watch -> 211 Pending 精准选中审批）**：
  - `pub const ACTION_DOMAIN_WORKSPACE: &str = "workspace";`
  - `pub const ACTION_INSPECT_APPROVAL: &str = "inspect_approval";`
  - `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)] pub struct InspectApprovalPayload { pub host_id: Option<String>, pub shared_workspace_id: Option<String>, pub thread_id: String, pub interaction_id: String }`
  - 提供 `encode(&self) -> Option<String>` 与 `decode(raw: &str) -> Option<Self>`。

### 1.3 P1-11 Composer 草稿附加态快照与清理桥接端口（`contracts/ports.rs`）
- 定义只读快照与端口：
  - `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub struct ComposerExtraSnapshot { pub has_confirmed_slash: bool, pub confirmed_slash_label: Option<String>, pub has_config_override: bool }`
  - `pub trait ComposerDraftBridgePort { fn snapshot_for(&self, ui: &UiStore, draft_key: &str) -> ComposerExtraSnapshot; fn clear_extras_for(&self, ui: &UiStore, draft_key: &str); }`
- 在 `FeaturePorts` 中新增 `#[derive(Default)]` 兼容字段：`pub composer_draft_bridge: RefCell<Option<Rc<dyn ComposerDraftBridgePort>>>`，并提供 `set_composer_draft_bridge(&self, port: Rc<dyn ComposerDraftBridgePort>)`、`composer_extra_snapshot(&self, ui: &UiStore, draft_key: &str) -> ComposerExtraSnapshot`、`clear_composer_extras(&self, ui: &UiStore, draft_key: &str)` 三个便捷方法。

### 1.4 P1-01 不可变队列项预检身份上下文（`store/mod.rs` + `bridge/dispatch.rs`）
- 在 `store/mod.rs` 新增：
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct PreflightRequestContext { pub request_id: u64, pub draft_key: String, pub draft_version: u64, pub queue_item_id: Option<String>, pub annotations_fingerprint: String }`
- 在 `TransientState` 新增 `pub preflight_request_contexts: HashMap<u64, PreflightRequestContext>`，并在 `UiStore` 上提供 `register_preflight_context`、`preflight_context(request_id)`、`remove_preflight_context(request_id)` 辅助方法。
- 在 `bridge/dispatch.rs::handle_submit_draft` 构造 `PreflightReviewRequest` 时，若 `payload` 来自队列或含批注，也登记/清理上下文并保证与 `diff_preflight.rs` 缓存键兼容（不改动 `PreflightReviewRequest` 字段）。

### 1.5 P1-15 细粒度旁白流式信号拆分（`store/signals.rs` + `bridge/reducer.rs`）
- 在 `AppSignals` 新增 `pub btw_stream_rev: Signal<u64>`（`UiStore` 初始化为 `0`），在 `DirtyFlags` 新增 `pub btw_stream: bool`（更新 `DirtyFlags::is_empty()` 与 `AppSignals::commit_dirty()`）。
- 在 `bridge/reducer.rs`：
  - `CoreEvent::BtwExplainDelta { .. }` 仅设置 `dirty.btw_stream = true`（**绝对不再设置 `dirty.aux = true`！**）；
  - `CoreEvent::BtwExplainFinished { .. }` 设置 `dirty.btw_stream = true` 和 `dirty.aux = true`（结构终态变化才刷结构）。

---

## 二、本单直接全量闭环的父层及 `213`/`209`/`206` 阻断项（完整细节见 `.workorders/F-Wave2B/AUDIT_REPORT_R1.md`）

### 2.1 P1-05（父层侧：`bridge/reducer.rs` + `shell/layout.rs`）— 远端切换/重同步/关闭同步失效 Prompt Rail
- `bridge/reducer.rs`：在 `RemoteThreadOpened`、`RemoteThreadResynced`（或所有更新/替换 `active_remote_thread` 的远端分支）与 `RemoteThreadClosed` 分支均显式设置 `dirty.prompt_rail = true`（确保 `2417–2429`、`2557–2578` 及任意 `active_thread_changed = true` 均触发 `dirty.prompt_rail = true`）。
- `shell/layout.rs`：`rail_host` 的外层 `dynamic` 除 `prompt_rail_rev.get()` 外，显式订阅 `active_thread_changed` 对应的活动会话身份信号（若 `AppSignals` 尚未有独立 `active_target_rev` 信号，新增 `pub active_target_rev: Signal<u64>` 并在 `dirty.active_thread_changed` 时递增，然后在 `rail_host` 订阅 `store_rail.signals.active_target_rev.get()`！），确保宽屏且尺寸不变时从本地 A 切到远端 B、两远端同 ID 切换、远端重同步与关闭均立刻重挂/失效 Prompt Rail。

### 2.2 P1-07（父层 + 209 侧：`store/mod.rs` + `bridge/dispatch.rs` + `features/cards/approval.rs`）— 统一审批防重锁
- 在 `store/mod.rs` 新增共享键与状态：
  - `#[derive(Debug, Clone, PartialEq, Eq, Hash)] pub struct SharedInteractionKey { pub host_id: Option<String>, pub shared_workspace_id: Option<String>, pub thread_id: String, pub interaction_id: String }`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub enum SharedSubmissionState { InFlight, Failed(String) }`
  - 在 `TransientState` 新增 `pub shared_interaction_submissions: HashMap<SharedInteractionKey, SharedSubmissionState>`，在 `UiStore` 上暴露：`begin_interaction_submission(&self, key: SharedInteractionKey) -> bool`（已在 `InFlight` 返回 `false`，否则置 `InFlight` 返回 `true`）、`fail_interaction_submission(&self, key: &SharedInteractionKey, reason: String)`、`clear_interaction_submission(&self, key: &SharedInteractionKey)`、`is_interaction_submitting(&self, key: &SharedInteractionKey) -> bool`、`interaction_submission_state(&self, key: &SharedInteractionKey) -> Option<SharedSubmissionState>`。
- 在 `bridge/dispatch.rs` 的 `UiIntent::ResolveApproval(decision)`：
  - 构造 `key = SharedInteractionKey { host_id: decision.host_id.clone(), shared_workspace_id: decision.shared_workspace_id.clone(), thread_id: decision.thread_id.clone(), interaction_id: decision.interaction_id.clone() }`；
  - 若调用方尚未先占锁，先尝试原子占锁（已 `InFlight` 且由同一调用流程标记跳过重复检查的情况要区分：建议在 `TransientState` 记录由 `begin_interaction_submission` 返回的 token，或统一让 `dispatch.rs` 自身做唯一防重并在失败/断连/背压耗尽时立刻 `fail_interaction_submission` + 写 `last_approval_dispatch_receipt`！最干净的做法：`ResolveApproval` 入口检查：若 `shared_interaction_submissions.get(&key) == Some(&SharedSubmissionState::InFlight)` 则**直接丢弃重复派发**并写 `Rejected("审批提交中")`；否则置 `InFlight`，派发 `UiCommand`，若无 live transport / `Disconnected` / `Backpressure` 耗尽则立即置 `Failed(reason)` 并写 `Rejected(reason)`；成功入队/发送则保持 `InFlight` 直到 `reducer.rs` 收到该交互已解决/移除或对应 `CoreEvent::Error` 时 `clear_interaction_submission`！）；
  - 更新 `features/cards/approval.rs::try_submit_approval` 改为读写 `UiStore` 这套统一锁（并与 `domain` 保持同步以不破坏现有 `cards` 单元测试！），这样 `209` 卡片和 `211` 详情共享**同一把锁**，在途期间交替点击批准/拒绝绝不产生第二条命令，不同交互可独立处理，失败后才允许重试！

### 2.3 P1-12（父层 + 213 + 206 侧：`contracts/ports.rs` + `features/commands/palette.rs` + `features/sidebar/mod.rs`）— 让注册命令真正可执行
- 在 `contracts/ports.rs::PaletteCommandRegistry` 中：
  - 保留既有 `register(&self, spec: PaletteCommandSpec)` 签名 100% 不变；
  - 新增 `executors: RefCell<HashMap<&'static str, Rc<dyn Fn(&FeatureCtx)>>>`（`PaletteCommandRegistry` 的 `Debug` 手写实现即可）及：
    - `pub fn register_with_handler(&self, spec: PaletteCommandSpec, handler: impl Fn(&FeatureCtx) + 'static)`
    - `pub fn execute(&self, cx: &FeatureCtx, id: &str) -> bool`（不持 borrow 调用 handler，存在并执行返回 `true`，否则 `false`）
    - `pub fn has_handler(&self, id: &str) -> bool`
- 在 `features/commands/palette.rs`：
  - `PaletteRow::RegisteredCommand(reg_idx)` 执行时：关闭面板后，先调 `cx.ports.palette_commands.execute(cx, spec.id)`；若返回 `false` 再兜底派发 `UiIntent::Custom { domain: "palette", action: spec.id.to_owned(), payload: Some(spec.category.to_owned()) }`；
  - `PaletteRow::File(i)`：打开 `WorkspaceTree` 后同时支持 `workspace / preview_artifact`（派发 `domain: "workspace", action: "preview_artifact", payload: Some(file_path)`，与 `211` `workspace/mod.rs:1458` 精确对齐！）；
  - 消除 `palette.rs:1424` 的 `unreachable!()`（改为安全 no-op 返回）。
- 在 `features/sidebar/mod.rs`：
  - 将全部 5 个 `sidebar.*` 注册命令（`sidebar.toggle`、`sidebar.focus_search`、`sidebar.new_thread_menu`、`sidebar.add_workspace`、`sidebar.open_peers`）改为 `register_with_handler` 绑定真实执行动作（切换侧栏展开/折叠、聚焦侧栏搜索框并同步打开侧栏/抽屉、打开新建会话菜单、打开添加本地工作区弹窗/触发选目录、打开 Settings → Peers），同时在 `sidebar` 的 `intent_handler` 中也兼容接收 `domain == "palette"` 且 `action.starts_with("sidebar.")` 的兜底路径！

### 2.4 P1-13 & P2-04 & P2-06（`store/mod.rs` + `bridge/dispatch.rs` + `bridge/reducer.rs` + `features/commands/{mod,import_modal,palette}.rs`）— 导入断连/背压永不锁死弹窗 + 完整来源隔离 + 15px 字号
- **P1-13**：
  - 在 `store/mod.rs`（`TransientState`）新增：
    - `#[derive(Debug, Clone, PartialEq, Eq)] pub enum ImportDispatchOutcome { Accepted, QueuedBackpressure, Disconnected, Rejected(String) }`
    - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct ImportDispatchReceipt { pub seq: u64, pub outcome: ImportDispatchOutcome }`
    - `pub import_dispatch_seq: u64`、`pub last_import_dispatch_receipt: Option<ImportDispatchReceipt>`、`pub import_terminal_failure: Option<(u64, String)>`；
  - 在 `bridge/dispatch.rs`：
    - 派发 `UiCommand::ImportSessions { .. }` 时，记录 `import_dispatch_seq += 1` 与 `last_import_dispatch_receipt`（区分 `Accepted`、`QueuedBackpressure`、`Disconnected`、`Rejected`）；
    - 当发生 transport 断连（`1028–1057`）或背压队列取消/耗尽的命令为 `UiCommand::ImportSessions` 时，写入 `import_terminal_failure = Some((seq, reason))` 并设置 `dirty.overlay = true; dirty.transient = true;`！
  - 在 `features/commands/{mod,import_modal}.rs`：
    - 点击导入前记录 `prev_seq`，派发 `UiCommand::ImportSessions` 后立即检查 `last_import_dispatch_receipt`：若 `Disconnected` / `Rejected(reason)`，**绝不进入 `importing = true` 锁定态**，直接展示明确错误提示并保持可关闭/可重试；
    - 仅当 `Accepted | QueuedBackpressure` 时进入 `importing = true`；
    - 订阅/响应 `import_terminal_failure`（断连或背压取消）以及 `CoreEvent::Error`：立即释放 `importing = false`、清理来源、展示明确错误并恢复 Esc / 关闭按钮 / 遮罩可退出！
- **P2-04**：
  - 将导入来源从裸 `Option<String>` 升级为完整目标结构 `ImportOriginTarget { is_remote: bool, host_id: Option<String>, shared_workspace_id: Option<String>, local_thread_id: Option<String>, batch_seq: u64 }`，准确区分「本地空白新稿」「远端会话」「本地具体线程」；
  - 在所有终态（成功、失败、断连、背压取消、手动关闭弹窗）清空来源；
  - 仅当无失败、有成功导入且当前活动目标与原 `ImportOriginTarget` 仍严格一致时才自动跳转首个本地导入结果；
  - 修复 `palette.rs:1825–1836` 关闭/接受动作后不再回焦即将卸载的面板输入框，确保关闭后恢复合理焦点。
- **P2-06**：
  - 修复 `features/commands/import_modal.rs:803–807, 1190–1194, 1236–1241`：将「当前工作区过滤」与「样本」中文 UI 标签与路径拆开（标签使用 `>= 15px` UI 字号，路径/代码使用 `>= 13px`），保证全项目普通 UI 文字严格 `>= 15px`。

### 2.5 P1-14（`store/mod.rs` + `bridge/reducer.rs` + `bridge/dispatch.rs` + `features/commands/{mod,palette}.rs` + `features/sidebar/{mod,tree}.rs`）— 搜索代次单次消费与错误域完全隔离
- 在 `store/mod.rs`（`SearchCoordinator` / `TransientState`）：
  - 按消费者严格分离结果序列号、代次与错误槽：
    - `palette_search_results` + `palette_search_result_seq: u64` + `palette_search_result_generation: u64` + `palette_search_error: Option<(u64, String)>`
    - `sidebar_search_results` + `sidebar_search_result_seq: u64` + `sidebar_search_result_generation: u64` + `sidebar_search_error: Option<(u64, String)>`
  - 在 `bridge/reducer.rs`：
    - `SearchResults` 到达时按目标消费者写入各自的结果、`result_seq += 1`、`result_generation` 并清除该消费者自己的 error（**绝不清除另一消费者的 error**）；
    - `CoreEvent::Error { operation: "SearchThreads", .. }` 到达时根据 `coord.in_flight`（或 `pending_dispatch`）的消费者与代次，**仅写入对应消费者的 error 槽**（移除跨消费者共享的 `coord.last_error` 污染！）；
  - 在 `bridge/dispatch.rs`：派发任一消费者搜索请求时，仅清除该发起消费者自己的 error，绝不清除另一消费者的 error！
  - 在 `features/commands/{mod,palette}.rs`：
    - `palette` 维护 `last_consumed_result_seq: u64`；
    - 仅当 `palette_search_result_seq > last_consumed_result_seq` 且 `palette_search_result_generation == pending.generation` 且 `pending.dispatched == true` 时才消费一次并推进 `last_consumed_result_seq`！
    - 彻底杜绝「A -> B -> A 期间侧栏回包或 overlay 重同步触发旧 A 缓存提前清掉新 A 等待」的串扰！
  - 在 `features/sidebar/{mod,tree}.rs`：仅读取 `sidebar_search_error` 与 `sidebar_search_results`，不受命令面板搜索或错误影响。

### 2.6 P2-05（父层侧：`bridge/dispatch.rs`）— 统一 `MarkChangesRead` 模型写入路径
- 在 `bridge/dispatch.rs` 的 `UiIntent::CoreCommand(cmd)` 中为 `UiCommand::MarkChangesRead { thread_id }` 增加显式分支：
  - 由唯一写者 `bridge/dispatch.rs` 执行 `ui.model.borrow_mut().mark_thread_changes_read(thread_id)`（先记录是否变动）并置 `dirty.workspace = true; dirty.sidebar = true;`，再通过 `dispatch_core_command` 下发 `UiCommand::MarkChangesRead`；
  - 若传输断开发送失败，不静默假装已读或做必要状态回退/标记需要刷新（保持后端一致）。

---

## 三、单元测试覆盖要求（务必写入对应 `tests.rs` 或模块测试）
1. **P1-05**：本地 A → 远端 B 打开/重同步/关闭均触发 `dirty.prompt_rail = true` 与 `active_target_rev` 递增。
2. **P1-07**：统一 `SharedInteractionKey` 锁阻止同交互在途二次派发（模拟 209 卡片先派、211 再派或反向），不同交互互不阻塞，断连/失败立即解锁可重试，交互解决后清理。
3. **P1-12**：`PaletteCommandRegistry::register_with_handler` + `execute` 验证全部 5 个 `sidebar.*` 命令从命令面板真实列表执行产生可见状态变化。
4. **P1-13 & P2-04 & P2-06**：导入在断连、背压取消、CoreError、正常完成下的解锁与终态验证；空白本地新稿 vs 远端切换来源隔离验证；`import_modal` 中文标签字号 `>= 15px` 验证。
5. **P1-14**：`A -> B -> A` 交错侧栏成功/失败与 overlay 重同步，断言旧 A 绝不提前消费新 A 等待、最终仅展示新 A 结果、侧栏与命令面板错误完全零串扰。
6. **P1-15**：`CoreEvent::BtwExplainDelta` 仅置 `dirty.btw_stream = true` 且 `dirty.aux == false`；`BtwExplainFinished` 置 `dirty.btw_stream = true` 与 `dirty.aux = true`。
7. **P1-02 / P1-04 / P1-06 / P1-11**：`is_known_synthetic_quote_annotation` 合法合成引用放行 + 未知/损坏锚点拒绝；`BtwSelectionPayload` / `InspectApprovalPayload` 编解码往返；`ComposerDraftBridgePort` 默认与注册读写。

## 四、交付检查清单
1. 运行 `rustfmt --edition 2024 --check` 覆盖全部修改的 `.rs` 文件确认退出码 `0`；
2. 检查 `git diff --name-only b818ff95..HEAD` 严格仅含白名单文件，且 `git status --short` 干净；
3. **严禁运行任何 `cargo` / `rustc` 命令**；
4. 干净提交到 `wo/213b-wave2b-parent-closure` 并回报精确 `HEAD SHA`、修改文件清单与逐项闭环说明。
