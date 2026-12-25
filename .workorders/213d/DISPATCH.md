# 派工任务书：`213d` — `F-Wave2B` R1 对话流与消息增强全量闭环（`features/transcript/**` + `features/message_extras/**`）

- **基线与工作树**：切自 `213b` 合入后的 `feat/nsh-migration` HEAD；专属隔离工作树 `wo__213d-wave2b-transcript-extras-closure`（分支 `wo/213d-wave2b-transcript-extras-closure`）。
- **严格可写白名单（与其他两路 `213c`/`213e` 100% 零文件重叠）**：
  1. `crates/app-nsh/src/features/transcript/**`
  2. `crates/app-nsh/src/features/message_extras/**`
  - **严禁**修改其他任何目录（包括 `contracts/`、`store/`、`bridge/`、`shell/`、`features/{sidebar,composer,cards,workspace,auxiliary,commands}/**`）！
- **绝对红线**：
  - **严禁运行任何 `cargo` / `rustc` 命令**；只允许 `rustfmt --edition 2024 --check` 与 `git`；严禁调用交互提问工具；
  - 生产代码严禁出现 `.unwrap()` / `.expect(...)` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`。

---

## 必须 100% 闭环的 5 项 P1 + 3 项 P2（对照 `.workorders/F-Wave2B/AUDIT_REPORT_R1.md`）

### 1. P1-02（210 侧：`message_extras/preflight.rs`）— 统一识别 212 合法合成引用，严拒损坏消息批注
- 使用 `213b` 在 `contracts/ports.rs` 固化的 `is_known_synthetic_quote_annotation`（识别 `btw-conclusion`、`workbench-btw-conclusion`、`scratchpad-note` 与合法 `file-preview` 锚点并校验非空 ID/摘录/合法区间）；
- 合法合成引用通过 210 预检（支持新会话无 `thread_id` 与既有会话发送）；
- 任何未知 `target_item_id`、空摘录、非法区间或真实损坏的消息批注仍严格进入正文查找并 fail-closed 拦截！

### 2. P1-03（`transcript/{coords,stream}.rs` + `message_extras/annotations.rs`）— Q 引用与 A 批注保留真实 RowKey/版本/UTF-16 端点并经 SourceMap 反算精确原文区间
- **彻底修复 `transcript/stream.rs:375–427`**：
  - **Q 引用（`UnfocusedSelectionAction::Quote`）**：绝不再硬编码 `0..selected_text.len()`！携带真实 `RowKey`、行内容版本与 UTF-16 起止端点，通过 `message_extras` 暴露的 SourceMap 反算函数（`plain_range_to_raw_ranges`）精确反算原文区间并保留跨段信息；若 SourceMap 尚未就绪或映射失败，明确拒绝/提示并保持安全状态（绝不猜测 `0..len` 写出错误锚点！）；
  - **A 批注（`UnfocusedSelectionAction::Annotate`）**：绝不再仅传 `item|text` 并在 `annotations.rs:1032–1096` 做首次 `find` 或 `0..` 猜测！传递结构化选区载荷（JSON 含 `row_key`、`content_version`、`start_utf16`、`end_utf16`、`selected_text`、`spans`），在 `annotations.rs` 中经 `plain_range_to_raw_ranges` 精确反算原文区间；若未就绪或映射失败，明确拒绝或等待，并同步回收 `overlays.annotation_popover_open` 浮层标记！
- 全面兼容重复词（如 `foo xx foo` 选第二个 `foo`）、中文、UTF-16 代理对（Emoji）、Markdown 链接与跨段选区，保证保存后高亮与发前预检均精确指向同一摘录。

### 3. P1-04（207 + 210 侧：`transcript/stream.rs` + `message_extras/annotations.rs`）— 统一 B 键与批注浮层送入旁白的精确协议
- `transcript/stream.rs:429–438`（B 键）与 `message_extras/annotations.rs:829–838`（批注浮层「送入 /btw」按钮）：
  - 统一构造 `213b` 在 `contracts/ports.rs` 固化的 `BtwSelectionPayload { host_id, shared_workspace_id, thread_id, item_id, item_seq, start_utf16, end_utf16, selected_text }`（填充选中行真实归属目标、行号、UTF-16 端点与选文）；
  - 仅在存在真实非空选区时派发 `UiIntent::Custom { domain: ACTION_DOMAIN_AUXILIARY, action: ACTION_ENQUEUE_BTW_SELECTION.to_owned(), payload: payload.encode() }`（无选区绝不推测或回退最后一条消息，仅可发打开旁白队列或提示）；
  - 注意不要再多发一次冗余 `OpenRightRoute` 导致状态重复切换（由 `212` 单消费者统一入队一次并打开旁白队列）。

### 4. P1-05（210 侧：`message_extras/prompt_rail.rs`）— Prompt Rail 响应完整活动会话身份并在点击前复核归属
- 修改 `prompt_rail.rs:734–770`：
  - 将活动目标（`target`）与锚点列表（`anchors`）的解析移入响应外层/内层 `dynamic` 内部，显式订阅 `active_target_rev` 与 `prompt_rail_rev`，绝不在 `dynamic` 外提前捕获过期 `anchors`/`target` 后返回空元素或锁死旧闭包；
  - 点击跳转（`939–940, 990–998, 644–675`）派发 `SelectThread` / `RevealAnnotation` 前，**再次实时核对当前 `ui.model.borrow()` 的活动目标身份**（区分本地、远端同 ID、两远端同 ID），归属不符则直接忽略，绝不对旧会话 A 派发任何跳转！

### 5. P1-06（207 侧：`transcript/watch_notice.rs`）— Watch 审批点击使用统一四元组协议
- 修改 `watch_notice.rs:763–791`：使用 `213b` 在 `contracts/ports.rs` 固化的 `InspectApprovalPayload { host_id, shared_workspace_id, thread_id, interaction_id }`，打开 `RightPanelRoute::Review(ReviewSubTab::Pending)` 后派发 `UiIntent::Custom { domain: ACTION_DOMAIN_WORKSPACE, action: ACTION_INSPECT_APPROVAL.to_owned(), payload: payload.encode() }`。

### 6. P1-12（207 侧：`transcript/stream.rs`）— 补齐 `jump_tool_item` 与 `focus_locate` 消费者
- 检查 `features/workspace/session_background.rs:138–140, 217–219, 293–295` 发出的 `jump_tool_item` 和 `features/workspace/session_context.rs:1058–1059` 发出的 `focus_locate` 的精确 `domain`/`action`/`payload` 格式，在 `features/transcript/stream.rs` 的 intent handler 中完整消费并触发对应的对话流定位/滚动/高亮（若目标不在当前会话或无效则提示 Toast）。

### 7. P2-01（210 侧：`message_extras/preflight.rs`）— 单入口补页去重与有界重试预算
- 确保 `210` 作为消息批注 `NeedPage` 补页的唯一发起方（与 `213e` 在 `composer/preflight.rs` 移除重复发起配合）：
  - 对同一 `(thread_id, cursor)` 严格去重；
  - 按原始提交请求累计总页数预算（上限 `MAX_PREFLIGHT_PAGE_STEPS = 32`），跨续验不得重置归零；
  - 达到上限、游标原地未推进或无更多历史时，明确进入 `Blocked` 终态并通知 `208` 终止等待（绝不无限循环等待）。

### 8. P2-02（`transcript/row.rs` + `message_extras/{mod,annotations,prompt_rail}.rs`）— 已挂载行精确滚动定位 + Prompt Rail 接入实时可见范围
- 在 `transcript/row.rs:1407–1436, 2068–2084, 2362–2379` 与 `message_extras/{mod,annotations}.rs:435–497`：
  - 让行内批注定位订阅/读取实时 pending reveal（匹配完整 `RowKey` + `request_id`，而非只比裸 `item` 且依赖行创建时的旧快照），保证已挂载长行先后跳转两个不同批注均能精确定位，且滚轮取消或切换同名会话后绝不跳回旧目标；
- 在 `prompt_rail.rs:762–770`：将自动高亮接入真实可视范围信号/状态（不再传死 `None, true`）。

### 9. P2-03（207 侧：`transcript/stream.rs:718–775`）— 分页观察器仅消费属于主对话流的分页回执
- 修改 `transcript/stream.rs:718–775`：遇到 `OlderTranscriptPageLoaded` 时先校验归属（排除 `PageConsumer::LibraryInspector` 检视器页，并核对当前活动会话身份与在途请求），绝不因检视器翻页误清主流的 `pending_older`、`pending_until_seq` 或触发无关投影重算！

---

## 单元测试要求（写入 `features/transcript/tests.rs` 与 `features/message_extras/tests.rs`）
1. **P1-02**：`btw-conclusion`、`scratchpad-note` 在新会话（无 `thread_id`）和已有会话均返回 `Ready`；未知 `target_item_id` 与损坏区间仍返回 `Blocked`；
2. **P1-03**：`abc def` 选 `def` 按 Q、`foo xx foo` 选第二个 `foo` 按 A、中文/Emoji 代理对/Markdown 链接选区反算后，断言原文区间、高亮与预检三方一致；SourceMap 未就绪时拒绝并回收 `annotation_popover_open`；
3. **P1-04**：B 键与批注浮层均发出结构化 `ACTION_DOMAIN_AUXILIARY / ACTION_ENQUEUE_BTW_SELECTION`，准确携带旧消息 A 的归属与选区；
4. **P1-05**：本地 A → 远端 B 同 ID、两远端同 ID、远端重同步/关闭场景下，Prompt Rail 状态刷新且旧点击校验拦截；
5. **P1-06 & P1-12**：Watch 审批点击发出结构化 `InspectApprovalPayload`；`jump_tool_item` 与 `focus_locate` 精确触发定位；
6. **P2-01 & P2-02 & P2-03**：原地游标/超 32 页/无历史均收口终态；已挂载长行连续跳两个批注精准命中 + 滚轮取消不回跳；检视器分页事件不清理主流 `pending_older` / `pending_until_seq`。

## 交付要求
- `rustfmt --edition 2024 --check` 覆盖全部修改文件 `exit=0`；
- `git diff --name-only <base>..HEAD` 严格仅含白名单文件，`git status --short` 干净；
- 严禁运行 `cargo` / `rustc`；提交至 `wo/213d-wave2b-transcript-extras-closure` 并回报 HEAD SHA 与逐条验证摘要。
