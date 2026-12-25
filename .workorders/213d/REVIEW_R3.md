Verdict: approve_with_notes | P0: 0 / P1: 0 / P2: 3

# R-213d · 修复单 `213d` Round 3 终审（对话流与消息增强全量闭环）

## 0. 审查边界与证据

- 工作树：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213d-wave2b-transcript-extras-closure`
- 分支 HEAD：`8fb09f5fa45689ef4e948f4b44a9b424969b741a`
- 本轮增量区间：`429c69182ae33f4b4fed8f03197e38aa8d0b558a..8fb09f5fa45689ef4e948f4b44a9b424969b741a`（1 个提交 `8fb09f5`）
- 完整区间：`7b83f4245ba6be6f30427781d04d637ed8e384c3..8fb09f5fa45689ef4e948f4b44a9b424969b741a`
- 本轮独立执行：`git log/diff/status/--check`、逐文件源码审阅、生产代码红线检索、12 文件 `rustfmt --edition 2024 --check`（退出码 0）。
- 严禁项遵守：本轮未运行任何 `cargo` / `rustc`，未修改任何业务源码；唯一写入为本报告。
- S 提供的外部实证（`MODIFIED_COUNT=12`、`cargo check` 0 告警、`cargo test -p workbench-app-nsh --locked` 3/3 轮 285 passed / 0 failed）仅引用，未重跑。

### 红线与白名单核查（完整区间 `7b83f42..8fb09f5`）

| 检查项 | 结果 |
| --- | --- |
| 白名单 | 通过。`git diff --name-only` 共 12 个文件，全部位于 `crates/app-nsh/src/features/{transcript,message_extras}/**`（本轮改动 9 个，全部在白名单内） |
| 工作树 | 干净（`git status --short` 空），HEAD 与 `8fb09f5...` 一致 |
| 格式 | 12 文件 `rustfmt --edition 2024 --check` 退出码 0；`git diff --check` 无输出 |
| 生产代码显式失败调用 | 10 个生产文件检索 `.unwrap()` / `.expect(` / `panic!` / `todo!` / `unimplemented!` / `unreachable!()`：0 命中 |

## 1. R2 全部遗留项复核

| R2 项 | R3 结论 | 核对要点 |
| --- | --- | --- |
| P1-1 展开 `TurnProcess` 聚合行选区 | **已闭环（主路径）** | `row.rs` 给 TurnProcess/ToolGroup 容器加 `.select_none()`，工具卡等普通 `text(...)` 继承不可选，同时 209/207 的正文字节点显式 `select_text()` 覆盖继承保持可选；`stream.rs:509-660` 新增 `collect_expanded_turn_process_segments` 按渲染子项顺序累加各消息 TextView `SourceMap::plain_len()` + 块间 `\n\n`（2 UTF-16），`collect_display_row_selection_spans` 将 cell 偏移按段拆分为精确子项 `SelectionPlainSpan`（`proc-note-1`、`proc-note-2` 均正确），`parse_selection_event` 按锚点段回填真实子项 `RowKey`；R3 测试覆盖展开 TurnProcess 内首/次子项 Q/A/B、同进程跨子项与跨行选区，均断言到正确 `item_id` 与源码区间。 |
| P1-2 补页错误清理 | **已闭环（主路径）** | 新增 `last_dispatched_local_older_thread` / `last_dispatched_remote_older_target` 记录 210 最近派发目标，`notify_preflight_page_error` 按显式目标 → 最近派发 → 活动线程 → 唯一 pending 线程逐级解析并仅清理对应 pending；错误 latch `PageLoadFailed` 并通知 208；重试新请求可重新派发；`dispatch_preflight_older_page` 记录派发目标并在对应旧页回执/错误时清理。并发 A/B 测试验证不误杀另一线程。 |
| P2-1 非补页事件误锁 | **已闭环** | `PreflightPageEventKind::{OlderPageReply,PassiveRefresh,ThreadClosed}` 保持：Newer/ThreadSelected/ThreadTail/RemoteOpened/RemoteResynced(非 OlderHistoryPage) 仅做只读常驻检查；`OlderPageReply` 才推进预算/判停滞；`ThreadClosed` 清理。R3 回归通过。 |
| P2-2 分页观察器归属 | **已闭环** | `is_accepted_local_transcript_page` 现在无论 `inspector_gen` 是否为 0，都强制校验 page 已真实落地到 `ui.model` 的本地线程（items 常驻、earliest/latest 与 has_older/has_newer 一致），空页/代次丢弃页均被拒；R2/R3 测试覆盖 `inspector_gen == 0` 的未落地陈旧页不再清主流分页或误锁 preflight。 |
| P2-3 定位终态与行内高亮 | **已闭环** | `jump_tool_item` 在历史耗尽与 `CoreEvent::Error` 两类失败路径均清理 `active_reveal` / `pending_reveal_annotation` 并输出明确 Warning Toast（远端错误按 host/thread 精确匹配）；`focus_locate` 支持跨页续查、32 页上限、耗尽/加载失败终态；命中文本以 `focus-locate:<item>:<start>:<end>` 编码原始字节区间，经 `parse_focus_locate_raw_range` → `raw_range_to_plain_ranges` / `resolve_precise_reveal_range_for_row` 在 210 注入 `PRIORITY_SEARCH` 行内高亮并精确 `reveal_precise`，点击该高亮不再误开批注。测试断言 UTF-16 区间 `7..13`。 |
| P2-4 页面错误跨线程/宿主隔离 + 系统通知可复制 | **已闭环（主路径）** | 远端错误按 `LoadRemoteTranscriptPage(host/thread)` 精确匹配，不再清其他远端/本地会话的 pagination pending、`tool-jump` reveal 或 `pending_focus_locate`；移除了 `render_system_notice_card` / `render_child_stall_check` / `render_watch_wake_notice` 正文的 `.select_none()`，这些卡片恢复可划词复制，同时 `is_annotatable_transcript_item` 拒绝 Q/A/B 并回收浮层标记；R3 测试覆盖复制成功与 Q/A/B 拒绝。 |

## 2. P2 观察项（不阻塞放行，建议后续跟进）

### P2-1（残余边界）· 并发本地预检下无目标 `LoadOlderTranscriptPage` 错误仍可能错配线程

- 本地 core 错误统一为无目标 operation `"LoadOlderTranscriptPage"`（`core/src/command/dispatch.rs:2970-2977`），210 以单槽 `last_dispatched_local_older_thread` 推断目标。但 PageCoordinator 对第二个本地旧页请求是排队处理：先派发者才在途，后派发者仅进入 `queued_older_transcript`；若两个本地线程并发等待预检且**先派发的请求失败**，错误会被归到后派发的 `last_dispatched` 线程，导致后线程被误判 `Blocked`，真正失败的先线程 pending 未收到终态通知（208 需依赖取消/重试才回收）。
- 流侧 `CoreEvent::Error` 对无目标本地错误仍以 `active_local_tid` 归属：后台线程的预检补页失败可能清掉当前活动线程的 `pending_older/pending_until_seq`、`pending_focus_locate` 或 `tool-jump` reveal。
- 建议：在 210/207 侧维护已派发本地旧页的 FIFO（派发入队，`OlderTranscriptPageLoaded`/`Error` 按队首消费），或由父层/桥接在错误中携带真实 thread 目标；补充“两线程并发、先派发者失败、后派发者排队”的错误隔离测试。

### P2-2（边界）· `is_accepted_local_transcript_page` 对空页/重复页仍可被构造绕过

- `pagination.rs:560-600` 对 `page.items.is_empty()` 使用 `.all(...)` 恒真；若一张被 reducer 丢弃的陈旧空页带 `earliest_seq: None`（或 `earliest_seq >= 当前 earliest`）、且 `page.has_more == thread.has_older_history`，且此时无 `older_pending_dispatch`（空页特判不生效），守卫仍会放行并清空主流分页/触发 `OlderPageReply`。实际 SQLite 空页大概率带 `earliest_seq`，风险有限，但建议对空页额外核对 `total_items/earliest` 与当前模型一致性，或仅在 reducer 确认应用（如 `latest_seq`/`earliest_seq` 实际推进或 total 匹配）时放行。

### P2-3（边界）· TurnProcess 段间分隔符固定为 2 与工具卡复制回归

- `stream.rs:106` 固定 `TURN_PROCESS_BLOCK_SEPARATOR_UTF16 = 2`，对应 NSH `block_break` 仅在相邻两行均为单文本行且垂直间距 ≥ `BLOCK_BREAK(8pt)` 时插入空行（`selection.rs:1032-1055`、`766-771`）。若前/后消息 TextView 以多列行（如表格末行多 cell）收尾/起始，`block_break` 为 false，实际分隔符为 1 个 `\n`，后续子项 offset 会整体偏 1 UTF-16；简单段落/代码/列表消息不受影响。建议改为基于实际渲染几何或与 NSH 共享同一分段算法，至少补表格边界回归。
- TurnProcess/ToolGroup 容器统一 `.select_none()` 后，209 工具卡内普通文本继承不可选，用户在展开过程/工具组内无法划词复制工具卡文字（系统通知/巡检/唤醒正文的复制已恢复）。若工具卡无独立复制按钮，建议以“可复制但拒绝 Q/A/B”为目标，将不可批注判定保持在选区动作解析层而非整体关闭文本选择。

## 3. 测试与证据复核

- R3 新增测试覆盖：展开 TurnProcess 子项/跨子项/跨行选区 Q/A/B 精确映射（`transcript/tests.rs:4618` 起）、`inspector_gen == 0` 陈旧页拒绝、`focus_locate` 行内 UTF-16 高亮、远端错误隔离与 `jump_tool_item` 错误终态清理、系统通知/巡检卡片可复制但拒绝 Q/A/B；`message_extras/tests.rs` 新增并发本地预检错误隔离与 `inspector_gen == 0` 陈旧页/焦点高亮用例；既有测试 fixture 随 `is_accepted_local_transcript_page` 收紧同步补齐了页面落地前置步骤，未发现弱化断言。
- 现有测试未覆盖的边界：两线程并发预检中“先派发者失败、后派发者排队”的错误归属（P2-1）；TurnProcess 内表格多列块边界的分隔符长度（P2-3）；空页无 `earliest_seq` 的陈旧丢弃页（P2-2）。
- S 提供的 285 passed / 0 failed 与 0 告警作为外部实证引用；本轮未重跑 cargo/rustc。

## 4. 终审结论

R2 报告的 1 项 P1 与 4 项 P2 主路径均已闭环，无新增 P0/P1；剩余 3 项为并发/边界/UX 类 P2 观察项，不影响本轮放行。建议 `approve_with_notes`，并在后续维护中按 P2-1～P2-3 跟进。
