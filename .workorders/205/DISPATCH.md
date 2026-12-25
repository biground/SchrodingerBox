开始前必须先阅读 `C:\Users\cyt4b\.agents\skills\workorder\references\worker-discipline.md` 并严格遵守全部执行者宪法！

# 工单 205 | Stage 1 大模块 #5：Core↔NSH 60 tok/s 响应式桥接、双窗 Signal Store、三栏光学骨架与 11 个 Stage 2 并行插槽冻结

## 绝对红线（必读）
1. **严禁自行运行 `cargo build` / `cargo check` / `cargo test` / `cargo metadata`**！由主监督 S 统一串行设置 `CARGO_BUILD_JOBS=2` 验证并回传结果。
2. **严格遵守白名单**：仅允许新增/修改 `crates/app-nsh/src/{bridge/**,store/**,contracts/**,shell/**,features/**,lib.rs,main.rs,runtime.rs}` 与按需 `crates/app-nsh/Cargo.toml`。**绝不改动 `crates/app/**`、`crates/core/**`、`third_party/**`、以及 `204` 独占的 `theme/**` / `window/**` / `platform_open.rs`**（直接调用 `204` 暴露的公开 API）。
3. **严格遵循双权威基线**：开工前必须完整阅读：
   - `.workorders/200/DECISION-MEMO.md` 第 5 章（共享契约）与第 6 章（§6.1–§6.6 全量架构决议与 11 单文件所有权冻结！）
   - `.workorders/200/DEEPSEEK-50FILE-AUDIT.md` §2（`205` 遗漏点清单）与 §3（防冲突解耦要求）
   - NSH 上游真实 API：`.workorders/nsh-upstream-ref/crates/nsh-core/src/{element/reactive.rs,element/desktop.rs,element/ambient.rs,element/task.rs,drag.rs,keymap.rs}`
   - 对照基线：`crates/app/src/layout/{mod,view,events,navigation,session_tabs,automation}.rs`

## 核心使命
`205` 是整个 Stage 1 的**主干冻结点**：完成后，`crates/app-nsh` 必须具备真实可连接 `workbench-core`、可处理 60 tok/s 流式增量与 `Lagged` 恢复、零空闲重绘、支持双可见窗口（`workbench` + `settings`）且完整冻结 11 个 Stage 2 并行插槽的可运行骨架——确保后续 `206`~`216` 11 张工单并发施工时 **55 对文件零冲突、无需修改任何父文件**！

## 具体交付模块（严格按 `200/DECISION-MEMO.md` §6.1–§6.5）

### 1. `crates/app-nsh/src/contracts/`（冻结所有跨域类型、意图、拖拽与扩展端口）
- `contracts/mod.rs`：统一导出。
- `contracts/intent.rs`：定义强类型 `UiIntent` 枚举（覆盖全 11 域核心意图：`SelectThread`、`NewThread`、`SendDraft`、`SteerOrQueue`、`AttachReference`、`OpenRightRoute`、`CloseRightPanel`、`ToggleSidebar`、`OpenSettings(SettingsSection)`、`CloseSettings`、`OpenPalette`、`OpenImportModal`、`SwitchSessionTab`、`CloseSessionTab`、`ReopenClosedTab`、`ResolveApproval`、`SubmitQuestion`、`SubmitRollbackEdit`、`ForkFromMessage`、`RevealAnnotation`、`CiteBtwConclusion`、`UpdatePreferences`、`ToggleBackgroundMode`、`ExplicitQuit`、`DispatchCore(UiCommand)` 等），各域组件只发 `UiIntent`，模型写入口唯一归 `205` reducer/dispatcher。
- `contracts/drag.rs`：冻结全局唯一 `pub struct DraggedThreadRef(pub ThreadReference);` 与 `pub fn thread_drag_value(reference: ThreadReference) -> DragValue`（预留给 `216` 注入 6 DIP slop 的平台钩子 `set_thread_drag_slop_hook`）。
- `contracts/viewport.rs`：冻结 `TableViewportHook`（预留给 `210`/`216` 注册定制横向滚轮包装器 `fn(Scroll) -> Scroll`）、`GhostPresentHook`（预留 `ghost_presented` 回调口）与 `RenderLatencySample` 埋点采样口（供 `217` 消费，不改泵）。
- `contracts/ports.rs`：定义 Stage 2 11 个子域的零冲突插槽契约：
  - `FeatureCtx`（携带 `store: Rc<UiStore>`、`emit: Rc<dyn Fn(UiIntent)>`、`window_scope` 等）
  - 全部插槽枚举/trait/结构：`RightPanelRoute`、`SessionSubTab::{Context, Btw, Background}`、`PaletteCommandSpec`（登记表接口）、`SettingsExtraSection`、`CardRenderPort`、`MessageExtrasPort`、`RailSlotPort`、`AuxSlotPort`、`SettingsExtraPagesPort`。

### 2. `crates/app-nsh/src/store/`（细粒度 Signal Store，严禁整 Store 单 Signal）
- `store/mod.rs`：定义 `UiStore`（`model: RefCell<WorkbenchStore>`、`signals: DomainSignals`、`rows: RefCell<HashMap<RowKey, RowSlot>>`、`core: Option<Arc<CoreHandle>>`、`preferences: Signal<UiPreferences>`、`toast: RefCell<ToastController>`、`focus_rings: RefCell<FocusRingRegistry>`、`metrics: RefCell<PumpMetrics>`）。
- `store/signals.rs`：按域切分细粒度 `Signal`（`app_rev`、`theme_mode`、`settings_open`、`settings_section`、`sidebar_collapsed`、`sidebar_width`、`right_panel_open`、`right_panel_width`、`right_panel_route`、`active_thread`、`session_tabs_rev`、`sidebar_rev`、`composer_rev`、`workspace_rev`、`peers_rev`、`usage_rev`、`monitor_rev`、`update_pill_label`、`overlay_rev`、`toast_rev`、`pipeline_label` 等），提供只读 selector 与 `batch(|| publish(dirty))` 单次发布；严禁把整份 `WorkbenchStore` 塞进每 token 触发的单个 Signal！
- `store/rows.rs`：定义 `RowKey { origin: Origin, thread: String, item: String }`、`Origin::{Local, Remote { host: String }}`、`RowSlot { owner: Owner, content_rev: Signal<u64>, meta_rev: Signal<u64> }`，在 app owner 下通过 `create_root` 动态创建并在列表回收/清理时 `owner.dispose()`（零泄漏、非活动行零重排）。
- `store/selectors.rs`：只读投影视图函数，彻底取代原 GPUI `layout/view.rs:3443-3520` 每帧 `cx.set_global` 10+ 临时全局总线（为 `206`~`215` 提供干净只读快照/selector）。

### 3. `crates/app-nsh/src/bridge/`（单订阅、60 tok/s 16ms 合并、有序归约与 Lagged 恢复）
严格按 `200/DECISION-MEMO.md` §6.1–§6.3 实现：
- `bridge/ingress.rs`：`CoreIngress { handle: Arc<CoreHandle>, events: EventSubscription<SequencedEvent> }`；在 `runtime.rs` 启动 `CoreRuntime::spawn_file`（`primary_subscription = false`）后**先 `subscribe_events(DEFAULT_EVENT_CHANNEL_CAPACITY)` 再发初始命令**（含同步 `UiPreferences` 下的 `with_watchdog_config` / `UiCommand::SetWatchdogConfig`、若 `!remote_access_enabled` 发 `UiCommand::StopPeerServer`、`LoadInitialState`、`HydratePinnedThreads`），解决 `R-201` P2-6 遗留项！
- `bridge/stream.rs`：流式增量合并器（本地 `StreamDeltaBatcher::new(16, 256)`，远端 16ms / 4096B 并按 `host/thread/kind` 隔离）；仅合并相邻同 `(origin, thread, item, kind)` 正文增量，遇到任何非同流事件（`Upsert`、`TurnStopped`、切页、退出等）先 `flush_now` 再应用下一项；独立保留 `ReasoningDelta.is_summary`、`ToolOutputDelta`、`BTW` 与正文隔离；首次未刷时设单次尾部 `timer`，严禁每 token 推迟。
- `bridge/recovery.rs`：`PumpMetrics`（`received / accepted / duplicate / gap / lagged / committed_chunks / pending_bytes / last_applied / resync_generation`）、`EventSeqGuard` + 正向跳号检测；`Lagged` 恢复协议（先刷尽前缀 → 记录 `missed_from_seq` → 仅收到真 `Lagged` 后调一次 `ack_resync()` → 随后串行单飞 `LoadInitialState` → `HydratePinnedThreads` → 选中线程尾页重载，保护未落库本地草稿不覆写）。
- `bridge/reducer.rs`：唯一写入者 `reduce(ui, event, dirty, effects)`，按域分发（`transcript` / `usage` / `workspace` / `btw` / `peers` / `settings`），先归约释放 `RefCell` 借用，再 `batch(|| publish(dirty))` 单次通知，最后执行有序副作用；不依赖中间 Signal 值。
- `bridge/dispatch.rs`：命令派发封装（处理 `Queued` / `Coalesced` / `Backpressure` / `Disconnected`；Backpressure 保留待发载荷并触发去重 Toast，绝不静默丢弃），以及 `UiIntent` 统一路由。
- `bridge/pump.rs`：在应用根通过 NSH `spawn(async move { ... })` 运行事件泵——空时 `rx.recv_async().await` 休眠（零轮询、零空闲重绘），有帧时限量批收（最多 128 帧或 ~2ms 预算，超量先入本地 FIFO 前段再用短 timer 让出 engine，隐藏窗不依赖可能暂停的 RAF）。

### 4. `crates/app-nsh/src/shell/`（三栏光学主布局、顶栏、快捷键守卫、18 层 Esc 栈、会话标签与双窗模型 v2）
严格覆盖 `200/DECISION-MEMO.md` §6.4 与 `DEEPSEEK-50FILE-AUDIT.md` §2（205 全部遗漏项）：
- `shell/layout.rs`：
  - 响应式断点引擎 `ShellMetrics` 与 `HeaderPlan`（严格对齐 `DRAWER_WIDTH=440`、`TREE_WIDTH=248`、`RAIL_WIDTH=56`、`MIN_CANVAS=784`、`DOCK_MIN_WIDTH=1280`、`vw>=1560` 冷启动有 pending 自动展开右栏；`compact<900` 顶栏预算逐级降级）；
  - 三栏主壳：左侧 248/56 DIP（挂 `features::sidebar::mount`）、中间主区（挂 `features::transcript::mount` + `features::composer::mount` + `features::message_extras::mount_rail`）、右侧按需 440 DIP 抽屉/停靠区（挂 `features::workspace::mount`）。
- `shell/topbar.rs`：44 DIP 光学顶栏（窗口控制区 `window_drag` + `window_control`、`46 DIP` 按钮规范、会话标签条、`render_pipeline_label()` 诊断微标、主窗顶栏更新 pill `format_update_pill_label`、顶栏 5 秒可见门控内存监控摘要、快捷打开终端/文件夹按钮、`Ctrl+K` 命令入口、设置入口）。
- `shell/splitter.rs`：左右分隔条 + 中间正文宽度缓冲线（`WO-063` 外移防首字误触 8 DIP 命中带 + 键盘可达 ←/→ 步进 16 DIP / Home 复位 / 双击复位）。
- `shell/shortcuts.rs` & `shell/esc_stack.rs`：
  - 完整移植 `ShellShortcutGuard` + `decide_global_shell_shortcut`（`Ctrl+,` / `Ctrl+K` / `Ctrl+N` / `Ctrl+Shift+N` / `Ctrl+O`、`Ctrl+Tab` / `Ctrl+Shift+Tab` / `Ctrl+1..9` / `Ctrl+Shift+T` 恢复关闭标签、`F6` / `Shift+F6` 区域焦点循环 `collect_visible_f6_regions`、无输入聚焦时 `Ctrl+C` 复制选区与单键 `Q`/`A`/`B`、全屏 `F11` / `Cmd+Ctrl+F`）；
  - 完整移植 **18 层 `decide_main_window_esc_action` 优先级栈** + `has_blocking_modal_overlay`（11 个阻断层）。
- `shell/session_tabs.rs`：会话标签页模式状态机（置顶/固定/关闭栈恢复/子菜单 ↑↓EnterEsc/与 `UiPreferences.session_tabs` 双向同步）。
- `shell/overlays.rs`：全局弹层/模态栈（挂 `features::commands::mount`、`features::message_extras::mount_lightbox`、Toast 浮层、模态阻断背景）。
- `shell/mod.rs`：应用根双可见窗口声明（**严格按 `200/DECISION-MEMO.md` §6.4 窗口模型 v2**：同时声明 `window().id("workbench")` 与 `window().id("settings").kind(WindowKind::Normal).modal(false).open(...)`，均共享同一 `Rc<UiStore>`，由应用根唯一挂载 `set_tray(...)` 与 `on_app_quit` 优雅关闭序列）。

### 5. `crates/app-nsh/src/features/`（冻结 11 个 Stage 2 并行子域空入口）
- 创建 `features/mod.rs` 并为 11 个 Stage 2 工单各创建独立的 `features/<domain>/mod.rs` 可编译占位入口（带清晰 `FeatureCtx` 签名与 TODO 指向对应单号，确保 `206`~`216` 只需替换各自子目录，**零修改 `features/mod.rs`、`shell/**`、`lib.rs`**）：
  - `features/sidebar/mod.rs`（206）
  - `features/transcript/mod.rs`（207）
  - `features/composer/mod.rs`（208）
  - `features/cards/mod.rs`（209）
  - `features/message_extras/mod.rs`（210）
  - `features/workspace/mod.rs`（211）
  - `features/auxiliary/mod.rs`（212）
  - `features/commands/mod.rs`（213）
  - `features/settings_shell/mod.rs`（214）
  - `features/settings_extra/mod.rs`（215）
  - `features/platform/mod.rs`（216）

### 6. 全覆盖纯 Rust 单元测试
覆盖以下高价值契约（放在 `bridge/`、`store/`、`shell/` 下）：
1. **60 tok/s 模拟流式合并与边界序单测**：连续 1000+ delta（含中英文/emoji/reasoning/tool/upsert/turn_stopped）经 `StreamDeltaBatcher` + `reduce` 与逐条同步对照逐字节一致，seq 零重零漏、非同流必先 flush。
2. **`Lagged` 过载恢复单测**：注入 `Lagged` 哨兵 → 验证先刷前缀、记录 `missed_from_seq`、调 `ack_resync()` 后发恢复命令、保护未落库本地草稿不被旧快照覆盖、正向跳号不盲调 ack。
3. **18 层 Esc 栈、12 项 `ShellShortcutGuard`、`F6` 区域循环、`Ctrl+1..9`/`Ctrl+Shift+T`、响应式断点（`vw=850/1100/1300/1600`）与分隔条键盘步进单测**。
4. **`RowSlot` 动态创建/回收与单行更新局部性单测**。
5. 顺手修复 `R-201` P2-1（`shutdown_core()` 文档精确说明仅 claim 到活跃 `CoreHandle` 时返回 `true`）。

## 验收标准
1. 严格遵守白名单，零 GPUI 依赖、零 QuickJS 依赖；对改动文件执行 `rustfmt --edition 2024`（仅 rustfmt，**严禁运行 cargo**）。
2. 所有 NSH API 必须核对 `.workorders/nsh-upstream-ref` 真实签名。
3. 11 个 `features/<domain>/mod.rs` 接口完整冻结，可被后续 `206`~`216` 零冲突并发替换。
4. 在 worktree (`wo/205-bridge-layout-shell`) 提交干净中文 commit 并回报 `HEAD SHA`、改动清单与单测覆盖点。
