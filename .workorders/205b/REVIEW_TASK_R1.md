# 独立代码审查任务书：`R-205b`（Round 1）

- **审查对象工单**：`205b` — F-Stage1 预备单 B（F1–F7 + F8 应用侧 + 第五节 30 分钟微调）
- **审查分支与精确 SHA**：`wo/205b-f1-f7-shared-prep` @ `abf339bbf232a5c53dde019291d567c4d997becf`
- **基准提交**：`491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`
- **Worktree 只读目录**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205b-f1-f7-shared-prep`
- **冻结 Diff 文件**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205b\REVIEW_DIFF.patch`
- **终审权威依据**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT.md`（F1–F7、F8 应用侧、第五节 30 分钟微调）

## 审查纪律
1. 你是**独立只读审查员（`R-205b`）**，严禁修改任何文件、提交或运行 `cargo` 编译命令。
2. 主监督已完成串行验证：
   - `rustfmt --edition 2024 --check`：全量通过（exit 0）
   - `cargo test -p workbench-app-nsh`：**68 passed; 0 failed; 0 ignored**（0 告警）
   - `cargo check -p workbench-app-nsh --bins --tests`：通过（exit 0）
3. 请逐项对照 `AUDIT_REPORT.md` 做对抗式核查（特别警惕 `RefCell` 重入、循环引用、退出竞态、未接线的死接口）：
   - **白名单合规**：仅修改 `crates/app-nsh/src/**`（绝未改动 `Cargo.toml`/`Cargo.lock`/`build.rs`/`third_party/**`/`crates/app/**`/`crates/core/**`）。
   - **F1**：`main.rs` 仅 Windows 启用 `tray_double_click: true`；App 根单一 `effect` 统一管理 `set_tray` 与 `set_quit_mode`（无窗口关闭回调/dispatch/reducer/pump 竞争性注册）；隐藏态关后台（1002）先恢复主窗再撤托盘。
   - **F2**：完整草稿单写者契约（正文/引用/批注/图片/文件/条件清除）+ `CoreEvent::DraftSaved` 持久化确认水位 + `SendDraft`/`QueueDraft`/`SteerDraft` 分离（远端新建走 `CreateRemoteThread`）+ `PreflightReviewPort` fail-closed（有批注无复查器则 `Blocked` 并保留完整草稿）。
   - **F3**：背压队列非空时后续写命令禁止 `try_send` 插队、耗尽保留完整载荷至可手动重试/取消状态、Toast 带文本按钮+`prune_expired` 定时器、`Weak<UiStore>` 防循环强引用；统一异步退出流程（封新命令 → 刷流防重入 → 全量脏草稿刷 `SaveDraft` → 泵存活期间等待匹配 `DraftSaved` 上限 250ms → 撤托盘 → `request_shutdown` → 后台 `shutdown_core` 回传后再 `desktop::quit()`）。
   - **F4**：`SearchPageLoaded` 分流 Sidebar vs Palette（绝不污染侧栏搜索集）；`ThreadTailPageLoaded`/`ThreadOlderPageLoaded`/`ThreadSelected` 核对最新选择意图与 Transcript vs LibraryInspector 消费域；恢复命令携带 `generation`+`target` 且新代 `Lagged` 立即作废旧代未发命令；一次性首快照超时看门狗检查 `is_running()`。
   - **F5**：同键行（`InteractionResolved`/`ToolStopped`/远端 interaction/同键页替换）用真实 `item_id` 精确 bump `meta_rev`/`content_rev`；支持 `viewing_archived_thread` 且 `bump_*` 不为未访问历史行凭空建槽；`CardTargetContext` 接入 `CardRenderPort`；`MessageHostContext` 与 `RevealAnnotationRequest`（含 `host_id`）冻结 `207↔210` 契约。
   - **F6**：真实 DB 用 `WorkbenchStore::empty_for_persistence()`；会话标签待 `PinnedThreadsHydrated` 后统一校准且新开标签持久化写回；`UiPreferencePatch` 字段级合并避免覆盖主窗状态；Settings 窗保存真实 `WindowRef` 并由挂载确认、聚焦复用、预留 `214` 窗口内 Esc/`mod+w` 拦截；监控/内存轮询门控与变化过滤。
   - **F7**：640–759 DIP 右栏可达性 + 冷启动 `vw>=1560 && has_pending` + CLI `--tab`；`shell/layout.rs` 顶栏与各槽拆为稳定宿主（杜绝无关信号重挂载 `composer`/`transcript` owner）；`shell/overlays.rs` 全窗模态宿主 + 统一 Esc/Shortcut/F6 阻断优先级；**共享文件 11 处 `< 15px` 字号违规全部清零**。
   - **F8 应用侧 & 30 分钟微调**：`GhostPresentReceipt` 区分候选存在与已呈现；`RenderLatencySample` 统一普通/边界/尾刷 + 窗口归属 + 流式汇总；`pump.rs` 128 帧 / 2ms 预算**覆盖归约时间**并把余帧留本地 FIFO 最前让出；`platform_open.rs` 跨平台本地时间助手；条件释放 `q/a/b`、真实顶栏激活/最大化与可读标题、GTK4 诊断与 `GlassRole::Drawer`、`runtime.rs` `shutdown_core` 注释。

## 必答输出格式
1. **Conclusion**：`approve` / `approve_with_notes` / `request_changes`（任一 P0/P1 必须 `request_changes`）
2. **Checked Scope & SHA**：确认 `abf339bbf232a5c53dde019291d567c4d997becf` 与核查清单
3. **P0 / P1 Findings**（如有附精确 `file:line` 与最小修复建议）
4. **P2 Notes**
5. **F1–F8 Closure Matrix**
