# 派工任务书：`208` — Wave 2A 底部悬浮输入坞全量 1:1 迁移（`features/composer/**`）

- **冻结基线与分支**：切自 `feat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9`（独立 worktree 分支 `wo/208-feature-composer`）。
- **独占可写白名单**：**仅限** `crates/app-nsh/src/features/composer/**`（子模块如 `dock.rs`, `prediction.rs`, `slash.rs`, `mention.rs`, `queue.rs`, `attachments.rs`, `popovers.rs`, `usage_bar.rs`, `preflight.rs`, `tests.rs` 均放该目录下）。**严禁**修改 42 份冻结父文件（见 `.workorders/F-Stage1/FROZEN_BASELINE_SHA256.json`）、`features/mod.rs`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`third_party/**`、`Cargo.toml`、`Cargo.lock` 或任何其他域文件！若发现缺失共享能力，立刻停手回报主监督 `S`，绝不越界改父文件。
- **绝对红线**：
  1. **严禁运行任何 `cargo` / `rustc` 命令**（由主监督 S 统一串行编译测试）；允许 `rustfmt --edition 2024 --check` 检查本域 `.rs` 文件与 `git status`/`git diff`/`git commit`。
  2. **15px 最小字号铁律**：所有 UI 正文、按钮、输入框与弹窗项字号 `>= px(15.)`（行内代码 `>= px(13.)`）。
  3. **严格遵守单写者草稿契约与 `DraftTarget`（F2 / R2-03）**：
     - 一切草稿内容变更（正文、引用、批注、图片、文件、条件清除）一律派发 `UiIntent::MutateDraft` 并显式传入准确目标（使用 `DraftTarget::{Current, LocalNewThread, Thread(String)}` / `from_target_owner`，绝不让空白本地新稿编辑回退覆盖已切入的活动会话！）；切会话/失焦时调用 `UiIntent::FlushDirtyDrafts`；
     - 拖入引用、BTW 回插、附件与发送共用同一草稿；绝不绕过 `MutateDraft` 直接改写 `store.model` 草稿字段。
  4. **必须接管排队/引导意图 + 唯一组合复查入口（R2 §四 / Prep-A / Prep-B 必验）**：
     - `bridge/dispatch.rs` 在无人接管 `QueueDraft` / `SteerDraft` / `SteerOrQueue` 时会退化为直接提交；因此 `208` 的 `install(cx)` **必须**经 `cx.register_intent_handler("composer-208", ...)` 消费 `QueueDraft`、`SteerDraft`、`SteerOrQueue` 并返回 `true`！
     - 队列每项保存独立 `queue_id` 与不可变原草稿快照；**严禁依赖单值 `last_thread_transition`**——通过 `store.drain_thread_transitions()` / 逐事件 `ThreadTransitionRecord { host_id, thread_id, prev_state, prev_running, next_state, was_user_stop }` 精确判定出队（同批 A 正常结束、B 运行、C 用户手动停止时，仅 A 自动出队！）；仅在出队时真正提交，且迟到队列回执绝不清除用户当前正在编辑的新草稿；
     - **唯一组合发前批注复查入口 (`preflight.rs`)**：`208` 持有待发快照与唯一发前复查编排（直接发送与队列出队均必经此入口），调用 `cx.store.preflight_review.borrow().review_before_submit(...)`（父层已是 `CompositePreflightReviewPort`，支持 `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS` 与 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` 无冲突共存）；无批注直接放行，有批注但复查器缺席时 fail-closed 拒绝并保留完整草稿；注册 `cx.register_preflight_revalidate_listener("composer-208", ...)` 接收 `210`（补页完成）与 `211`（后台磁盘 Diff 核验完成）的 `PreflightRevalidateNotice`，按 `request_id`、`owner`、`draft_key`、`draft_version`、`annotations` 与原快照单次重新核验（已编辑/已切走/失败均不发，`StaleLocked` 仅经重绑或删除解除，绝不把 `Loading` 当成功）。
  5. **零原始 token 订阅 & 单次挂载局部响应（R2 §四）**：
     - `shell/layout.rs` 只调用 `features::composer::mount(cx)` **一次**；必须在内部建立细粒度 `dynamic`/`computed`，确保无关摘要/设置更新绝不打断中文 IME、选区与焦点；
     - 仅经 `register_event_observer("composer-208", ...)` 消费有序非流式生命周期事件（`NextPromptsReady`、`PredictionTailPending`、`SlashTemplatesUpdated`、`TurnStopped`、`ThreadStateUpdated`、`RemoteThreadUpdated`、`DraftSaved` 等）与 `select_composer_{agy_mode, usage_metrics, long_session}` 只读投影，禁止订阅 per-token 行信号。
  6. **先读共享契约**：写代码前必读 `crates/app-nsh/src/contracts/{intent,ports,viewport,drag}.rs`、`store/{mod,signals}.rs` 与 `platform_open.rs`（本地时间助手）。
- **1:1 对照参考基线**：
  - `crates/app/src/composer/mod.rs`（悬浮光学底坞、动态占位符、32x32 底部图标按钮、附件/引用/批注/图片/文件/斜杠 chips、5 个 popover、执行计划条、长会话状态、排队顶盖 `DockCapKind`、工作中计时条）
  - `crates/app/src/composer/prediction.rs`（多行内联灰字预测、Tab/Esc/`Alt+[`/`Alt+]`/多候选 Up/Down、owner 隔离、尾延迟、IME 优先、零省略号完整后缀插入）
  - `crates/app/src/composer/slash.rs`（`/` 斜杠技能/指令浮层 + 提示词模板管理器模态：新建/编辑/删除/危险确认，通过 `SlashTemplatesUpdated` 与 `214` 双向同步）
  - `crates/app/src/composer/mention.rs`（`@` 文件/会话提及浮层）
  - `crates/app/src/composer/usage_bar.rs`（用量/上下文进度条、Codex 5h/周窗口本地时间、agy 配额、5 个 popover 互斥与外部点击关闭）
  - `.workorders/200/DECISION-MEMO.md` §3（多行灰字 + `ElementRef::insert_text` 原子撤销）& §5.3（`DraggedThreadRef` 双落点）& `.workorders/F-Stage1/AUDIT_REPORT_R2.md` §四（208 指导）

## 必达功能清单（目标还原度 95%–97%）
1. **悬浮光学输入坞与多行 `Input` (`dock.rs`)**：
   - 使用 `theme.glass(GlassRole::Dock)` 光学玻璃底坞、动态占位符（running/queued + macOS Cmd vs Ctrl 文案）、32x32 简约底部图标按钮（WO-016）；
   - 底部状态条（`工作中…` 实时秒表计时 + 停止按钮、长会话自动续接阶段胶囊、可折叠执行计划条）；
   - 多行文本输入绑定 `ElementRef`、selection/caret/composition 事件，支持 Enter 发送 / Shift+Enter 换行（遵循用户习惯与 IME 组合守卫，完整保留单换行与多空行）。
2. **多行内联灰字预测 + 原子插入 (`prediction.rs`，R2 §四 / Prep-E 必验)**：
   - 严格按 `DECISION-MEMO.md §3` 与 `AUDIT_REPORT_R2.md §四/五` 实现：
     - 同一裁剪区内光标锚定只读非命中灰字预览层，按 `D:157–160` 测量裁剪、核对 UTF-16 末端与 UTF-8 前缀；
     - 接入升级后的 `crate::contracts::GhostPresentTracker`（`new("workbench")`, `set_window_active`, `set_window_occluded`, `invalidate_on_window_blur`, `record_frame_skipped_or_failed`, `is_presented_for`），**严禁把“候选存在”或未绘制帧当成“已呈现”**：只有 owner、版本、候选轮次、选区、窗口、帧代、焦点、非遮挡、非 IME、已确认呈现回执全部吻合才接管 `Tab`！（清楚注释真实 compositor Present 生产者仍在 `202`/`216` 实机验证）；
     - 采纳时先令键失效，预检长度上限，调用 `ElementRef::insert_text(full_suffix)` 一次性原子插入完整后缀（**候选预览的省略号绝不进入正文**），实现一次 `Ctrl+Z` 完整撤销；
     - 支持 `Tab` 采纳、`Esc` 消除、`Alt+[` / `Alt+]` 循环切换候选、多候选可见时 `Up`/`Down` 切换；IME 组合输入、`/` 或 `@` 浮层打开、遮挡或失焦时自动撤销绑定。
3. **`/` 斜杠浮层 & 提示词模板管理器模态 (`slash.rs`)**：
   - 输入 `/` 触发可滚动浮层（列出已安装 Skills、内置命令与自定义模板），支持键盘上下/Enter/Esc；选中后渲染已确认斜杠 chip；
   - 实现提示词模板管理器模态（3 字段头 harness/model/thinking、新建/编辑/删除 + `dangerous_confirm` 二次确认），通过 `UiCommand` 持久化并监听 `SlashTemplatesUpdated` 与 `214` 保持双向同步；开关浮层/模态时同步更新 `store.overlays` 并 bump `signals.overlay_rev`。
4. **`@` 提及浮层 (`mention.rs`)**：
   - 输入 `@` 触发工作区文件与会话引用补全浮层（带 IME 守卫、键盘导航与模糊过滤），选中后经 `MutateDraft` 挂载文件或引用 chip。
5. **附件、批注架、`DraggedThreadRef` 落点与剪贴板/文件拖入 (`attachments.rs`)**：
   - 渲染全部 6 组 chips：批注架（`render_annotation_shelf` / 卡片槽）、图片 chips、文件 chips、已确认斜杠 chip、会话引用 chips；
   - 空态与底坞均挂载 `CanDrop` 接受 `DraggedThreadRef`（drop 时读取**当前**可写草稿 owner，发 `UiIntent::AttachReference`，按 `matches_same_thread` 去重，绝不改动正文/光标/IME）；
   - 外部文件拖入走 `on_file_drop`（区分图片/目录/远端限制，绝不把 `thread://` URI 当作文件路径）与 `Ctrl+V` 图片/文件粘贴处理。
6. **排队模式 (`queue.rs`) & 唯一发前批注复查编排 (`preflight.rs`)**：
   - 任务运行中支持排队多条后续消息，顶盖展示队列项并支持编辑、删除、立即 Steer 与回合结束后按逐事件 `ThreadTransitionRecord` 自动按序出队；
   - 直接发送与队列出队统一走 `preflight.rs` 复查编排，完整支持 `Ready` / `NeedPage` / `Loading` / `StaleLocked` / `Blocked` 与 `PreflightRevalidateNotice` 单次续验（核对原快照/版本/批注 ID，绝不把 `Loading` 当成功）。
7. **5 个互斥 Popover 与用量/配额栏 (`popovers.rs`, `usage_bar.rs`)**：
   - 完整实现 Plus / Harness / Model / Thinking / Permission(AgyMode & CodexMode) 五个可滚动浮层（防超框截断、互斥打开、外部点击关闭、抗重开，同步 `overlay_rev`）；
   - 实现底部用量/上下文栏（Token 进度条、Codex 5h/周限额重置倒计时严格调用 `crate::platform_open::unix_secs_to_local_ymd_hms` 等本地时间助手、agy 配额与刷新状态）；
   - 导出可共享的 `estimate_quota` 纯函数（供 `215` 复用）。
8. **`install(cx)` 与单元测试 (`tests.rs`)**：
   - 注册 `ShellFocusRegion::Composer` 真实 F6 焦点消费者（卸载时失效）、`register_event_observer("composer-208", ...)`、`register_intent_handler("composer-208", ...)`（接管 `QueueDraft`/`SteerDraft`/`SteerOrQueue` 返回 `true` 并处理 `DismissOverlay`）、`register_preflight_revalidate_listener("composer-208", ...)`；
   - 单测覆盖：
     - **灰字呈现守卫**：未绘制/错窗/旧帧/失焦/遮挡/跳帧绝不抢占 `Tab`；UTF-16/UTF-8 边界与中英 emoji 多行后缀裁剪；`insert_text` 长度限制且省略号绝不入正文；`Alt+[/]` 候选循环；
     - **队列逐事件前态与不误清**：同批 A 正常结束 + B 运行 + C 用户手动停止，仅 A 出队；迟到队列回执不清除用户新草稿；
     - **双替身复查编排（R2 §四 必验）**：用 `PREFLIGHT_SLOT_MESSAGE_ANNOTATIONS` 与 `PREFLIGHT_SLOT_DIFF_ANNOTATIONS` 两个替身验证无批注直发、缺复查器 fail-closed 保稿、`NeedPage`/`Loading` 后经 `notify_preflight_revalidate` 单次重验（编辑/版本漂移不发、`StaleLocked` 仅重绑或删除解除），证明 `2B` 无需回改 `208` 或父文件；
     - `/` 与 `@` 解析过滤、5 popover 互斥、`DraggedThreadRef` 去重与远端禁图、以及本域源码零 `< 15px` UI 字号静态检查。

## 提交与回报
- 运行 `rustfmt --edition 2024 --check` 覆盖 `crates/app-nsh/src/features/composer/**/*.rs` 确认 `exit=0`；
- 确认 `git status --short` 100% 落在 `crates/app-nsh/src/features/composer/**`（严禁运行 cargo）；
- 提交干净 commit 至 `wo/208-feature-composer` 并回报精确 HEAD SHA 与改动摘要。

## Stage 1 终审交接补充约束（AUDIT_REPORT_R4 §4 / R5 §3 / R7）
- 冻结基线已更新至 eat/nsh-migration @ 209552c55e367bcc871d5cdb8b0133e024a56af9（42 文件三口径 SHA256 以 .workorders/F-Stage1/FROZEN_BASELINE_SHA256.json 为准）。
- 本地新稿必须使用显式空键，None 代表当前目标；续验必须保存完整不可变的原始待发载荷与身份（owner、目标、批注、附件、版本和请求号，严禁只靠 matches_revalidate_notice 重构），Loading 态严禁发送；创建超时严禁自动重发；退出封口后停收编辑。
- **Prep-E 硬约束**：失焦、遮挡、切窗同步失效并推进 layout_rev；提交 Ghost 呈现帧时必须捕获当前 invalidation_generation 并随回执原样传回，严禁在回调时读取新代号覆盖旧值。
- **远端新建核验确认**：区分“结束等待”与“明确确认无残留”，后者通过 UiIntent::Custom { domain: "composer", action: "acknowledge_unresolved_remote_creates", payload }（payload: None 清当前远端草稿目标，或显式 "<host_id>\0<shared_workspace_id>" 仅清指定 (H, W) 队列与键控提醒，绝不误清无关错误）；已有在途创建保留原污染标记，不得据此推断该回包可认领。
- 保持 stimate_quota 估算接口清晰可复用，便于 Wave 2A 合入后 215（eatures/settings_extra/**）直接消费。
