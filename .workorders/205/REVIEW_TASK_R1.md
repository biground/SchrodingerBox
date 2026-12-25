# 独立代码审查任务书：`R-205`（Round 1）

- **审查对象工单**：`205` — Stage 1 大模块 #5：Core↔NSH 60 tok/s 响应式桥接、双窗共享 Signal Store、三栏光学骨架与 11 个 Stage 2 零冲突功能插槽
- **审查分支与精确 SHA**：`wo/205-bridge-layout-shell` @ `54fbbc33e708d61811ad61c5247270c6846938a0`
- **基准提交**：`50b7673d6e873ed95d6221ce98765ef4e77fb73c`（`wo/204-theme-window-tray`）
- **Worktree 只读目录**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__205-bridge-layout-shell`
- **冻结 Diff 文件**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\205\REVIEW_DIFF.patch`
- **架构定案依据**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\200\DECISION-MEMO.md`（§5.3、§6.1–§6.6）与 `DEEPSEEK-50FILE-AUDIT.md`（§2 `205` 遗漏点）

## 审查纪律
1. 你是**独立只读审查员（`R-205`）**，严禁修改任何文件、提交或运行 `cargo` 编译命令。
2. 主监督已完成串行编译与全量单测验证：
   - `cargo test -p workbench-app-nsh`：**45 passed; 0 failed; 0 ignored**（含 `sixty_tps_stream_coalescing_matches_sync_reference_byte_for_byte`、Esc 18 层、11 阻断层、快捷键、双窗、托盘等），零告警。
   - `cargo check -p workbench-app-nsh --bins --tests`：通过（exit 0）。
   - `rustfmt --edition 2024 --check`：全量通过。
3. 必须以代码行号与事实证据做对抗式核查，聚焦以下核心红线：
   - **白名单合规与零 GPUI/QuickJS**：仅修改 `crates/app-nsh/src/{bridge,store,contracts,shell,features}/**` 与 `crates/app-nsh/src/{lib,main,runtime}.rs`（确认未修改 `crates/core`、`crates/app`、`third_party`）。
   - **§6.1–§6.3 60 tok/s 桥接与恢复可靠性**：
     - 核查 `ingress.rs` 是否严格「先 `subscribe_events` 再发初始命令（`SetWatchdogConfig` / `LoadInitialState` / `HydratePinnedThreads`）」，且全进程只有唯一一次显式订阅，Settings 打开/切会话不重复订阅；
     - 核查 `pump.rs` 是否真正零空闲轮询（空时仅 `recv_async().await`）、128 帧 / 2ms 预算、溢出移到本地 FIFO 前端先消费、一次性尾部 timer 且**绝无 `RefMut` 跨 `.await` 借用 panic 风险**；
     - 核查 `stream.rs` 本地 16ms/256B 与远端 16ms/4096B 通道隔离、不混淆正文/思考摘要/工具输出/BTW、非同流事件先 `flush_now`；
     - 核查 `recovery.rs` 的正向跳号检测、先应用 Lagged 前缀再 `ack_resync()` 再发单飞恢复请求、不覆盖未落库新草稿版本；
     - 核查 `dispatch.rs` 的 `Backpressure` 载荷保留、去重 Toast 与 `UiIntent` 单一写入者契约；
     - 核查 `spawn_tray_pump` 是否真实消费 `tray_rx` 并路由 `ShowMainWindow` / `ToggleBackgroundMode` / `ExplicitQuit`（收口 `R-204` 备注 1）。
   - **§6.4 细粒度 Signal Store 与双窗模型 v2**：
     - 核查是否严禁把整份 `WorkbenchStore` 放入单一每 token 更新的 `Signal`；
     - 核查 `rows.rs` 在 app owner 下 `create_root` 建立 `RowSlot` 及 `owner.dispose()` 回收是否存在 owner 泄漏或 `RefCell` 重入 panic；
     - 核查 `shell/mod.rs` / `main.rs` 的双窗模型 v2（`window().id("workbench")` + `window().id("settings").open(settings_open)`），关闭 Settings 窗口不退出主窗，后台模式遵循 `QuitMode::Explicit`，退出路径遵循 `on_app_quit` 幂等清理。
   - **§6.5 11 个 Stage 2 零冲突功能插槽**：
     - 核查 `contracts/{intent,ports,drag,viewport}.rs` 与 `features/{mod,sidebar,transcript,composer,cards,message_extras,workspace,auxiliary,commands,settings_shell,settings_extra,platform}/mod.rs` 是否已为 Stage 2（`206`–`216`）预留足够干净、完备的端口与插槽（`CardRenderPort` / `MessageExtrasPort` / `RailSlotPort` / `AuxSlotPort` / `SettingsExtraPagesPort` / `PaletteCommandRegistry` / `TableViewportHook` / `GhostPresentHook` / `DraggedThreadRef`），确保 Stage 2 11 单无需回改 `205` 父文件；
     - 核查 18 层 Esc 栈、11 阻断层、12 项 `ShellShortcutGuard`、`F6` 区域循环、`Ctrl+Tab`/`Ctrl+1..9`/`Ctrl+Shift+T`、响应式断点（`vw<1280` 抽屉 / `440` 宽 / `44` 顶栏 / 外移防误触分隔条）与 `shell/mod.rs` 实际绑定是否一致，无空接线或死代码假挂载。
   - **安全性与运行期 Panic 风险**：
     - 重点排查 `RefCell::borrow_mut` 跨闭包/回调/Effect/Signal 通知链导致的运行期 `already borrowed: BorrowMutError` panic！

## 必答输出格式
请严格按以下结构输出最终裁决（所有问题附精确 `file:line` 证据）：
1. **Conclusion**：`approve` / `approve_with_notes` / `request_changes` 三选一（有任一 P0 或 P1 必须 `request_changes`）
2. **Checked Scope & SHA**：确认审查的精确 SHA 与核查文件清单
3. **P0 / P1 Findings**（阻塞项，如有则给出精确文件行号、触发路径与最小修复建议）
4. **P2 Notes**（非阻塞改进项）
5. **Stage-2 Readiness & Parity Assessment against 200 Memo (§6.1–§6.6)**
