# 独立代码审查任务书：`R-205c`（工单 `205c` — F-Stage1 Round 2 共享层串行收口）

## 1. 审查目标与基线
- **被审分支与精确 Commit SHA**：`wo/205c-stage1-r2-closure` @ `b7908a7bbcf93de5c812aa92a418e9563a6e046e`
- **工作区目录（只读审查）**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205c-stage1-r2-closure`
- **对比基准**：`feat/nsh-migration @ 380d701e56cc284269599a8a8a1cf2755fa95322`
- **完整增量补丁**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205c\REVIEW_DIFF.patch`
- **任务书与上游阻断报告**：
  - `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205c\DISPATCH.md`
  - `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT_R2.md`
- **主监督 S 已实证通过的串行验证**：
  - 白名单仅含 `crates/app-nsh/src/` 下 21 个共享层文件（`Cargo.toml`、`Cargo.lock`、`build.rs`、`third_party/**`、`features/**`、`crates/{app,core,cli,relay}/**` 零改动）；
  - `rustfmt --edition 2024 --check` 退出码 `0`；
  - `cargo test -p workbench-app-nsh --locked` 连续 2 轮多线程运行均 **80 passed / 0 failed / 0 ignored**；
  - `cargo check -p workbench-app-nsh --bins --tests --locked` 退出码 `0`，`workbench-app-nsh` **0 告警**。

## 2. 审查纪律（绝对红线）
- **严禁运行任何 `cargo` / `rustc` 命令**！
- **严禁修改任何业务源码、Git 状态或 worktree 文件**！你仅允许读取源码/补丁/报告，并将完整审查报告写入：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205c\REVIEW_R1.md`。
- 禁止空泛夸奖，必须以**对抗式反例推演**逐条挑战 `AUDIT_REPORT_R2.md` 的 7 组 P1 与 5 项 Prep！

## 3. 逐项对抗审查重点
请直接阅读工作区对应源码，针对以下每项尝试构造反例，核查是否仍有可触发的绕过、竞态、丢状态或错归属路径：

1. **`R2-01`（F3 受控退出与最后一窗）**：
   - `DesktopCoupled` 与 `BackgroundHost` 是否自启动即 `QuitMode::Explicit`？普通关闭最后一窗（或与 Settings 共存）是否绝对不会触发 NSH 框架自动 `DesktopCommand::Quit` 抢先截断 250ms `DraftSaved` 等待？
   - 等待期间根、泵与回执接收是否保持存活？超时、`applied == false`、被通道拒收、离线模式、重复退出、强制 `on_app_quit` 是否全部产出可核查诊断且 `shutdown_core` 最多执行 1 次、最终仅发出 1 次 `Quit`？
2. **`R2-02`（F3 写 A 耗尽阻断写 B/C）**：
   - 写 A 第 8 次失败进入 `waiting_manual` 后，队列中已有的 B 及新到写 C 是否 100% 阻塞且不再定时自旋重试？人工重试按 `A -> B -> C`？取消 A 仅释放 `B -> C`？
   - `flush_all_dirty_drafts` 是否彻底堵住绕过有序写队列直调 `core.try_send` 的后门？同键 `SaveDraft` 合并是否绝不越过因果屏障？退出封口被拒草稿是否绝不误记已保存？
3. **`R2-03`（F2/F4 本地与远端新建身份转换 + 空串草稿键）**：
   - `DraftTarget` 是否彻底隔离“当前活动会话”与“显式本地新稿 (`Some("")`)”，防止切到同版本会话 B 后迟到编辑写脏 B？
   - 远端新建 `CreateRemoteThread` 是否在发送前阻断非空 `references` 且保稿？是否登记 `PendingThreadCreate` 并串行单飞防错认任意同 host `RemoteThreadOpened`？成功后是否原子转换 `latest_selection`/流/标签/恢复目标并按版本匹配清稿？切走至 B 时是否绝不抢焦？
   - 本地首次 `ThreadCreated` / `PromptSubmitted` 是否将 `latest_selection` 从 `NewThread` 转为真实线程 ID？
4. **`R2-04`（F4 搜索与分页按消费域隔离与单飞）**：
   - `Sidebar` 与 `Palette` 搜索同词异页长、异词、关闭重开并发在途是否彻底不串包且 `Palette` 绝不改侧栏模型？
   - `Transcript` 与 `LibraryInspector` 对同线程异游标/双方向（含 `LoadTranscriptUntilSeq`）并发在途是否彻底不串包？
5. **`R2-05`（F4 恢复代过背压、先判归属再归约、真实远端错误与运行期超时）**：
   - 背压队列重发前是否核验 `generation`/阶段/目标，过期命令发送数是否严格为 0？耗尽/断连是否通知恢复协调器？
   - `classify_incoming_event` 是否先于 `reduce()` 拦截旧代快照与错目标包？
   - `parse_operation_and_target` 是否准确匹配 `OpenRemoteThread(host/tid)` / `RemoteThreadStream(host/tid)` 且忽略无关 host 错误？运行期每阶段是否有真实可触发的 `RecoveryTimeout` 出口而非永久隔离？
6. **`R2-06`（F6 单一权威标签 + 二次恢复保护 + 归档清理 + 启动正文加载）**：
   - 内存 `SessionTabs`、持久化 `UiPreferences` 与模型 retention 是否彻底收敛单一权威规则（顺序一致、64→65 边界一致、关闭撤销一致）？
   - 二次恢复是否重设 hydrate 保护？归档/远端撤权是否同步清标签与 active key？首屏有效活动标签是否调度 `SelectThread` 且新稿启动模式不被覆盖？
7. **`R2-07`（F8 满 128 帧让出、切段时间戳、内容绑定签收）**：
   - 连续 128 帧在 2ms 内完成且上游仍有积压时是否必然让出？
   - 接收时间是否出队即打点并随 FIFO 传递？A/B 切段是否立即重置 `first_received_at`？`enqueued_at` 是否严格 `Option<Instant>` 绝不伪造？
   - 可见内容签收是否按 `VisibleContentScope` 绑定内容，防止同一 `"workbench"` 窗口一帧签收隐藏会话？
8. **`Prep-A`–`Prep-E`**：
   - `Prep-A` 逐事件 `ThreadTransitionRecord`、`Prep-B` 多槽位 `CompositePreflightReviewPort` + `PreflightRevalidateRegistry`、`Prep-C` `TableScrollContext` 透传 + Rail `CardTargetContext` + `680↔760↔1280` 右抽屉同步 + `NarrowSidebarOverlayPort`、`Prep-D` Unix `libc::localtime_r`、`Prep-E` `GhostPresentTracker` 窗口/帧/失焦校验是否无遗漏、无 `RefCell` 重入 panic 隐患？

## 4. 报告格式要求
将审查报告写入 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205c\REVIEW_R1.md`，顶部必须给出明确结构化裁决：
- `verdict`: `approve` | `approve_with_notes` | `request_changes`
- `checked_commit_sha`: `b7908a7bbcf93de5c812aa92a418e9563a6e046e`
- 分级列出所有发现的问题（`P0` / `P1` / `P2`，均需附精确文件路径、行号与可复现反例路径）。
