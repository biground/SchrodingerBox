# 派工任务书：`207` — Wave 2A 主对话流全量 1:1 迁移（`features/transcript/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/207-feature-transcript`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/transcript/**`（子模块如 `stream.rs`, `row.rs`, `watch_notice.rs`, `watchdog.rs`, `empty_state.rs`, `pagination.rs`, `links.rs`, `coords.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件（见 `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json`）、`features/mod.rs`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`features/cards/**`、`features/message_extras/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock` 等任何白名单外文件！若发现缺失共享能力，立刻停手回报主监督 `S`，绝不越界改父文件。
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 检查本域 `.rs` 文件与 `git status`/`git diff`/`git commit`。
  2. **15px 最小字号铁律**：UI 正文/标签/按钮一律 `>= px(15.)`，行内代码 `>= px(13.)`。
  3. **行级增量刷新、60 tok/s 局部性与单次挂载（R2 §四）**：
     - `shell/layout.rs` 只调用 `features::transcript::mount(cx)` **一次**；必须在内部建立细粒度 `dynamic`/`computed`，绝不在 `mount()` 顶层一次性静态读信号；
     - 按 `(origin/host, thread_id, item_id)` 建稳定 `RowKey`，挂载每行必调 `store.rows.borrow_mut().ensure_slot(&row_key)`，读取该行独立的 `RowSlot { content_rev, meta_rev }`；
     - 流式行与有效跳转/批注锚点行必须调用 `store.rows.borrow_mut().protect_row(&row_key, true)`，并在流结束、取消、换目标与行卸载/回收时释放 `protect_row(&row_key, false)`；
     - **禁止**通过订阅全局 `sidebar_rev` 或 `workspace_rev` 掩盖行刷新！确保无关摘要或设置发布绝不打断选区、滚动与焦点。
  4. **207 → 209 / 210 无缝契约（R2 §四 必验）**：
     - 渲染交互卡/工具卡/计划卡时构造精确 `CardTargetContext { host_id, shared_workspace_id, thread_id }` 调用 `cx.ports.cards.render_interaction_card` / `render_transcript_card`；
     - 每条 Markdown 消息行创建并持有**同一个** `nsh_base::TextViewAnnotations` 实例，通过 `MessageHostContext` 传给 `cx.ports.message_extras.render_message_extras(&cx, &host, item)`（含真实 `RowKey`、`content_rev`、`table_viewport_wrap: wrap_table_scroll_with_viewport_hook`、`open_lightbox`、`restore_focus`、`reveal_request_id`、`reveal_cancelled`），并将该同一 `TextViewAnnotations` 与 `wrap_table_scroll_with_viewport_hook`（已在 `205c` 中完整保留 `TableScrollContext`！）注入 `TextView`；
     - 在本域冻结导出 `coords.rs` 清晰约定供 `210` 消费：外层选区与复制坐标、原文到展示 Markdown 映射、纯文本 UTF-16 端点、列表可见区及可撤销定位句柄（同时保持 `shell/layout.rs` 既有 `rail_host` 独立挂载，不重复挂载 Prompt Anchor Rail，但响应 `signals.reveal_annotation_rev` / `transient.pending_reveal_annotation` 驱动定位与滚动取消！）。
  5. **先读共享契约**：写代码前必读 `crates/app-nsh/src/contracts/{intent,ports,viewport}.rs` 与 `store/{mod,signals,rows}.rs`。
- **1:1 对照参考基线**：
  - `crates/app/src/thread/mod.rs`（左右彩色气泡、用户消息保留换行、过程自动折叠、工具合并展开、编辑回退重跑、仅助手消息「从此分叉」、离尾新消息提示与回底、`QuickStartMode` 空态、Pi 未登录 CTA、隐藏后台结清提示、运行中页脚计时）
  - `crates/app/src/thread/watch_notice.rs`（Watch WO-024 v2 Scheme A 协作脉络卡，按会话/来源折叠与点击跳转）
  - `crates/app/src/thread/watchdog.rs`（Watchdog 时间线告警卡与操作入口）
  - `crates/app/src/layout/transcript.rs`（上下边界自动双向历史分页、阅读锚点快照恢复、分页 prepend 迁移工具组展开状态）

## 必达功能清单（目标还原度 95%–97%）
1. **空态新会话视图 (`empty_state.rs`)**：
   - `QuickStartMode` 快捷入口卡片、工作区上下文提示、支持空态占位与 `DraggedThreadRef` 说明、无活跃会话时不抢占 F6 Transcript 焦点（与 `205` 一致）。
2. **对话流虚拟列表与行级渲染 (`stream.rs`, `row.rs`, `coords.rs`)**：
   - 左右区分的用户/助手气泡与高对比度配色（沿用 `theme::NshTheme` 五层色板，用户消息完整保留单换行与多空行）；
   - 助手 Markdown 正文使用 `nsh_base::TextView` 渲染并注入行级 `TextViewAnnotations` 与 `wrap_table_scroll_with_viewport_hook`（保留 `TableScrollContext`）；
   - **回合过程隔离与自动折叠**：思考/工具执行过程与最终回复分离展示，最终回复到达时自动折叠本 turn 过程并支持一键展开/收起；
   - **相邻工具调用合并分组**：复用 `cx.ports.cards.render_transcript_card` 渲染工具/Diff/计划/审批卡，传入真实 `CardTargetContext`，不与 `209` 重复造轮子；
   - **用户消息编辑→回退→重跑**：遵循 `can_show_user_message_edit_button` 规则，行内编辑框支持保存提交 `UiIntent::SubmitRollbackEdit` 与 Esc 取消（维护 `overlays.editing_user_message` 并 bump `signals.overlay_rev`）；
   - **助手消息专属「从此分叉」**：严格仅在助手消息显示分叉操作（用户消息绝无分叉按钮，遵循 WO-019），触发 `UiIntent::ForkFromMessage`；
   - **运行中页脚计时 + 隐藏后台任务结清提示** + **断连横幅 (`PendingCheck` / `RetryPrompt`)** + **Pi 未登录 CTA**（点击经 `crate::platform_open::launch_pi_login_terminal` 启动终端登录）。
3. **Watch 协作脉络卡 (`watch_notice.rs`) & Watchdog 告警卡 (`watchdog.rs`)**：
   - 完整实现 WO-024 v2 Scheme A 协作监听脉络卡与 Watchdog 时间线告警展示（读取 `store.watchdog_alerts`），支持点击 `thread://` / `workbench://` 链接跳转目标会话。
4. **双向自动历史分页、阅读锚点与 Reveal 取消 (`pagination.rs`)**：
   - 上/下边界自动触发 `UiIntent::LoadOlderTranscript { consumer: PageConsumer::Transcript, .. }` / `UiIntent::LoadNewerTranscript { consumer: PageConsumer::Transcript, .. }`；
   - 显示「加载更早消息」横幅、离尾「跳回底部」胶囊（追加到同一消息时不增加新消息计数）；
   - 维护顶部阅读锚点快照恢复与 prepend 时已展开工具组索引迁移；监听 `needs_page_reload_rev` 自动补拉非驻留页；
   - 监听 `signals.reveal_annotation_rev` / `transient.pending_reveal_annotation`：若目标行尚未挂载则保护并触发补页，挂载后滚动定位；用户手动滚动或切换目标时立即置 `reveal_cancelled.set(true)` 并释放锚点保护。
5. **`thread://` / `workbench://` 深度链接与未聚焦选区快捷响应 (`links.rs`)**：
   - 解析 `thread://<id>`、`sb://local/threads/<id>`、`workbench://...` 链接并派发 `UiIntent::SelectThread`；
   - 在 `install(cx)` 中：
     - 注册 `ShellFocusRegion::Transcript` 的真实 F6 焦点消费者（卸载时失效）；
     - 注册 `register_intent_handler("transcript-207", ...)` 处理 `TriggerSelectionAction(Copy|Quote|Annotate|SendToBtw)`、`ClearSelection`、`DismissOverlay`（退出用户消息编辑）；
     - 维护外层选区状态时同步更新 `signals.overlay_rev`（驱动父壳条件 `q/a/b` 快捷键重算）。
6. **单元测试（`features/transcript/tests.rs`）**：
   - 用空占位 `209`/`210` 及本地替身 `209`/`210` 覆盖：
     - 同 `RowKey` 增量更新不重建行、`ensure_slot` / `protect_row` / 结束与回收释放保护；
     - 归档/切会话释放保护、跨页反选/补页跳转、行回收后跳转重新保护、用户滚动取消 reveal；
     - 回合过程自动折叠、用户消息保留换行且无分叉按钮、编辑回退重跑守卫、Watch Scheme A 卡片解析、`thread://` 链接解析、双向分页 prepend 展开态迁移、离尾新消息计数不按 token 增长；
     - `CardTargetContext`（本地与远端主机）、同一 `TextViewAnnotations` 透传 `MessageHostContext`、`TableScrollContext` 保留与本域源码零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/transcript/**/*.rs` 确认 `exit=0`；
- 确认 `git status --short` 100% 落在 `crates/app-nsh/src/features/transcript/**`（严禁运行 cargo）；
- 提交干净 commit 至 `wo/207-feature-transcript` 并回报精确 HEAD SHA 与改动摘要。

## Stage 1 终审交接补充约束（AUDIT_REPORT_R4 §4 / R7）
- 冻结基线已更新至 eat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9（42 文件三口径 SHA256 以 .workorders/F-Stage1/FROZEN_BASELINE_SHA256.json 为准）。
- 严格使用 PageConsumer::Transcript，明确区分 Older、Newer 与 UntilSeq；切走或归档后核对活动正文；只对实际显示的**非空行集**签收可见性（零行必须跳过）。
- 保持 coords.rs 坐标投影清晰可复用，便于 Wave 2A 合入后 210（eatures/message_extras/**）直接消费。
