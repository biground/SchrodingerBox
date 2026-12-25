# 派工任务书：`205b` — F-Stage1 F1–F7 + F8 应用侧 + 可选 30 分钟微调一次性清零

- **执行分支 / Worktree**：`wo/205b-f1-f7-shared-prep`（基准 `feat/nsh-migration` @ `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`）
- **终审权威依据**：**务必先完整阅读** `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT.md`（全文 240 行），严格逐条落实 **F1 ~ F7**、**F8 应用侧（`viewport.rs` + `pump.rs` 采样/预算）**、以及第五节全部 **30 分钟可选微调**！
- **绝对红线**：
  1. **严禁运行任何 `cargo` 命令**（编译与单测由主监督 S 串行执行并反馈）。
  2. **严格白名单**：仅修改 `crates/app-nsh/src/**`（**严禁**修改 `Cargo.toml`、`Cargo.lock`、`build.rs`、`third_party/**`、`crates/app/**`、`crates/core/**`）。
  3. **分批小步写盘**：每改完 2–3 个文件就推进，避免单次静默超过 30 秒被看门狗判定卡死。
  4. **单测同步更新与扩充**：每组 F1–F8 均须配套精准的单元测试（覆盖最小反例回归），确保零告警且全量 `rustfmt --edition 2024 --check` 退出码 `0`。

## 逐项必须清零清单（严格对照 `AUDIT_REPORT.md`）

### F1（托盘根生命周期 + Windows 双击 + 隐藏时关后台恢复）
1. `crates/app-nsh/src/main.rs:77-85`：在 `AppOptions` 中仅 Windows 启用 `#[cfg(target_os = "windows")] tray_double_click: true,`（`202` 已合入本基线）。
2. **托盘注册唯一由 App 根持有**：收回 `shell/mod.rs:263-278`（窗口关闭回调）、`bridge/dispatch.rs`、`bridge/reducer.rs:1404-1409`、`bridge/pump.rs:884` 的竞争性 `set_tray` 调用！在 App 根 owner 内建立单一响应式同步机制（`effect` 或根持有的同步函数，订阅 `background_host_mode`、`main_window_hidden`、`shutdown_closing`），统一调用 `set_tray` 与 `set_quit_mode`，杜绝关窗时在被销毁的窗口分支 owner 下覆盖托盘回调。
3. **隐藏时关闭后台模式（1002）**：`bridge/dispatch.rs` 在隐藏态切换关闭 `BackgroundHost` 且未显式退出时，先恢复 `workbench_open=true` / `main_window_hidden=false`（保证主窗可见/重建并聚焦），再撤托盘图标，杜绝无窗无托盘僵尸进程。

### F2（完整草稿单写者契约 + 排队/提交分离 + 远端新建 + 210/211 异步发前复查接口）
1. 在 `contracts/intent.rs`、`contracts/ports.rs`、`bridge/dispatch.rs`、`bridge/reducer.rs` 补齐有类型的草稿写入契约（按 `draft_key` / 目标 owner 与期望版本调用 `WorkbenchStore` 既有草稿方法，返回/发布更新后版本与提交状态）：
   - 正文更新、增删引用、增删批注、增删图片/文件附件、清空/条件清除；切目标/隐藏/退出前按全部脏 owner 刷取 `SaveDraft`；
   - `reducer.rs` 真正处理 `CoreEvent::DraftSaved`（按 `draft_key`/`version`/`applied` 记录已持久化确认水位，供退出等待与 UI 确认）；
   - **分离普通提交与排队/引导**：`SendDraft`（立即提交，保留附件/文件列表，远端无 `thread_id` 时走 `UiCommand::CreateRemoteThread` 且校验 `host_id` + `shared_workspace_id`）与 `QueueDraft` / `SteerDraft`（携带 `submit_source` / 来源关联，队列回执不误清用户新草稿）；
   - **冻结 `208 -> 210/211` 异步发前复查端口（`PreflightReviewPort` / 请求-结果类型）**：在 `contracts/ports.rs` 冻结 `PreflightReviewRequest { request_id, draft_key, draft_version, annotations, ... }` 与 `PreflightReviewOutcome { Ready, NeedPage/Loading, StaleLocked { ... }, Blocked { reason } }` 及默认实现（无批注直接 `Ready`；有批注但无可用复查器/错 owner/损坏则 `Blocked` 禁发并保留完整草稿，绝不静默放行）。

### F3（背压因果保序 + 退出真等 `DraftSaved` 与非阻塞 shutdown）
1. **背压保序与载荷保留（`bridge/dispatch.rs` & `bridge/pump.rs`）**：
   - 当队列中存在未受理的写命令 A 时，后续相关写命令 B **不得**直接 `try_send` 插队越过 A（先排入 pending 尾部按因果顺序发送）；
   - 重试耗尽后**保留原载荷**转入可见待处理/可手动重试或取消状态（不再丢弃原 `UiCommand` 只留 kind），停止自动空转；Toast 同时设置文本按钮与类型动作，并调用 `prune_expired` 配合单次 timer 到期清理；
   - 修复循环强引用与 owner 寿命：`pump_flush_hook` / `backpressure_retry_hook` 使用 `Rc::downgrade(&ui)`（`Weak<UiStore>`）或退出时显式清空；重试 timer 严格由 App 根 owner 驱动。
2. **退出真等 `DraftSaved`（≤250ms）+ Windows `process::exit` 安全**：
   - 正常关窗、菜单/快捷键退出、托盘完全退出走统一异步收尾：`shutdown_closing = true` 封新业务命令 → 同步刷流（确保不重入 `PumpDriver` 借用）→ 遍历**所有脏草稿 owner**（含独立远端键，而非仅 `active_thread_id`）发送 `SaveDraft` 并记录 `(draft_key, target_version)` → 在泵仍存活期间通过异步等待（最多 `250ms` 超时）监听匹配的 `DraftSaved { draft_key, version, applied: true }` 回执（超时或 `applied=false` 显式记告警/状态，不伪报已保存）→ 撤托盘 → 调 `core.request_shutdown()` → 在非 engine 后台线程执行一次性 `shutdown_core()` 等待完成回传后，再调 `desktop::quit()` 终结应用！
   - 后台隐藏分支同样先刷脏草稿，但保持泵和 Core 存活。

### F4（搜索/历史页/选区回包归属分流 + 恢复代际严格取消 + 首快照超时）
1. **搜索与历史页归属分流（`store/mod.rs`、`bridge/reducer.rs`、`bridge/dispatch.rs`）**：
   - 在 `UiStore` 记录请求归属：`ActiveSearchRequest { consumer: Sidebar | Palette, query, inbox, page, generation }` 与 `ActivePageRequest { consumer: Transcript | LibraryInspector, target, generation }` 以及 `LatestSelectionTarget`；
   - `reducer.rs` 收到 `SearchPageLoaded` 时先核对归属：Palette 结果只进 `transient.palette_search_results`（绝不污染 `WorkbenchStore` 侧栏搜索集！），过期/已关闭面板的旧结果直接丢弃；
   - `ThreadTailPageLoaded` / `ThreadOlderPageLoaded` / `ThreadSelected` 先核对最新选择意图与消费域（Transcript vs LibraryInspector），非活动线程的回退回包只更新摘要或标重载，不抢焦点/不篡改 `active_thread_id`。
2. **恢复代际严控与失败退出（`bridge/recovery.rs` & `bridge/pump.rs`）**：
   - 每条恢复命令携带 `generation` 与 `target`，入队前与派发前二次校验，新代 `Lagged` 立即作废旧代未发命令（严禁 `[InitialStateLoaded(gen2), Lagged(gen3)]` 发出旧代 hydrate/select！）；
   - 恢复中用户切换目标即时刷新 `recovery` 目标，仅当前目标的快照才可结束隔离；快照错误/断连/超时提供可见错误与退出隔离路径；
   - `ingress.rs` / `pump.rs` 补齐一次性首快照超时看门狗：超时检查 `core.is_running()`，已退出明确报启动失败，存活则有界重取 `LoadInitialState` 一次。

### F5（同键行精确刷新 + 归档/驱逐边界 + 209 卡片身份 + 207→210 消息宿主契约）
1. **稳定行键内容/状态刷新（`bridge/reducer.rs` & `store/rows.rs`）**：
   - `InteractionResolved` / `ToolStopped` / 远端 interaction 更新 / 同键页替换：根据模型返回的 transcript 索引取得**真实 `item_id`**（绝不拿 `interaction_id` 当行键！），精确调用 `rows.bump_meta` / `rows.bump_content`；仅插入/删除/换序才通知 `keys` 信号；
   - `store/mod.rs` 按当前展示目标（含 `viewing_archived_thread`）取行；模型驱逐/切换时同步回收无消费者旧 `RowSlot`，且 `bump_*` 只更新已挂载槽（不给未访问的历史行凭空 `create_root` 建槽！），保护流式行与活跃锚点。
2. **209 卡片目标身份（`contracts/ports.rs`）**：
   - 新增 `CardTargetContext { host_id: Option<String>, shared_workspace_id: Option<String>, thread_id: String }`，更新 `CardRenderPort::render_interaction_card(&self, cx: &FeatureCtx, target: &CardTargetContext, card: &InteractionCard)` 与 `render_transcript_card(&self, cx: &FeatureCtx, target: &CardTargetContext, item: &TranscriptItem)`（同步更新 `features/cards/mod.rs` 占位签名）。
3. **207→210 共同消息宿主与定位协议（`contracts/ports.rs` & `contracts/intent.rs`）**：
   - 在 `contracts/ports.rs` 冻结 `MessageHostContext`（包含 `row_key: RowKey`、`content_rev: u64`、`annotations: nsh_base::TextViewAnnotations`、`table_viewport_wrap` 薄适配辅助、`open_lightbox` / `restore_focus` 句柄、`reveal_request_id` / 取消令牌等），更新 `MessageExtrasPort`、`RailSlotPort` 与 `RevealAnnotationRequest`（补齐 `host_id: Option<String>` 远端来源），并更新 `features/message_extras/mod.rs` 占位签名，使 `207` 与 `210` 共享同一 `TextViewAnnotations` 实例且完全解耦。

### F6（持久化启动空态 + 补页后再校准标签 + 字段级偏好更新 + Settings 窗真实 WindowRef + 轮询门控）
1. **启动空态**：`shell/mod.rs:163-170` 真实 DB 路径直接使用 `WorkbenchStore::empty_for_persistence()`，禁止用演示 `empty_state()` 再手置标志。
2. **会话标签补页校准与持久化**：
   - 首屏前同步 `pinned`/`tabs` 保留集合；**不在 `InitialStateLoaded` 时提前裁剪未加载的持久化标签**，待 `PinnedThreadsHydrated` 完成补页后再统一校准（区分“未加载”与“已归档/已删除”），且不把恢复期空页写回磁盘；
   - 线程创建/选择/远端打开时同步调用 `open_session_tab_preference` 持久化写回，与关闭/撤销对称。
3. **字段级偏好更新（`contracts/intent.rs` & `bridge/dispatch.rs`）**：
   - 新增 `UiPreferencePatch`（字段级变更枚举/补丁，或 `UpdatePreferencePatch` 意图）基于最新权威偏好合并变更，避免 Settings 表单旧副本覆盖主窗新开的标签/未读/宽度；仅当 watchdog 配置真变化时才下发 `SetWatchdogConfig`；统一 `theme_mode` 信号与 `tokens.rs` 主题全局修订来源。
4. **Settings 窗口真实挂载与 `WindowRef` 聚焦（`shell/mod.rs` & `bridge/dispatch.rs`）**：
   - 保存 Settings 窗口的真实 `WindowRef`，不再在窗口打开前乐观调用 `finish_open(true, true)`（改由 Settings `content` 挂载回调确认）；重复打开同一最小化/背景页时触发真实 `restore()/show()/focus()`；为 `214` 预留 Settings 窗口内优先拦截 Esc / `mod+w` 的钩子（IME→子弹层→未保存→Toast→关窗）。
5. **监控/内存轮询门控**：
   - 在 `UiStore` 固定 `workbench_window_active`、`automation_disable_polling`、`monitor_live_enabled` 与变化过滤（仅展示摘要真变化才置 `monitor_rev`/`topbar` 脏），提供主窗顶栏 5s 采样门控（隐藏/非活动/自动化时停采）。

### F7（640–759 窄窗可达性 + 稳定子树宿主 + 全窗模态层 + 共享文件 15px 违规清零）
1. **640–759 DIP 右栏可达性与断点对齐**：
   - `OpenRightRoute` / `CloseRightPanel` 改走 `WorkbenchStore` / `LayoutState` 的 `ensure_right_panel_visible` / `close_right_panel`（配合真实 `viewport_width`），使 640–759 抽屉可达、无覆盖时初始关闭、数据就绪后执行一次 `vw>=1560 && has_pending` 冷启动判断、透传 CLI `--tab` 初始路由并补窄屏侧栏入口。
2. **拆分子树避免无关重挂载（`shell/layout.rs`）**：
   - 将顶栏（`topbar`）、左侧栏（`sidebar`）、主对话流（`transcript`）、输入坞（`composer`）、右栏（`workspace`）拆为各自独立的稳定宿主，尺寸用局部样式信号绑定，**绝不**因 `sidebar_rev`/`workspace_rev`/内存样本变化导致整个三栏 `dynamic` 重跑并销毁 `composer`/`transcript` owner！
3. **全窗模态层与统一阻断优先级（`shell/overlays.rs` & `shell/esc_stack.rs` & `shell/shortcuts.rs`）**：
   - 为 `210` 灯箱与 `213` 命令面板提供独立全窗覆盖宿主（空态透传点击，打开时阻断背景滚动与全局动作）；
   - 将 `lightbox_open`、`scratchpad_conflict_open`、`import_sessions_open` 完整纳入统一 `ShellShortcutGuard`、`EscStackState` 与 `BlockingModalState` 优先级，确保 Esc 一次只关最上层并可归还焦点；F6 区域循环接入真实焦点消费者。
4. **清零全部共享文件 `< 15px` 字号违规**：
   - 修复 `AUDIT_REPORT.md` 实测点名的全部 11 处直接写小于 `15.` 的字号：`shell/topbar.rs:140,169,193,214,245,274,293,376,388`、`window/mod.rs:654`、`features/sidebar/mod.rs:38`（统一使用 `theme.font_size` / ≥`px(15.)` 合规令牌或图形图标，复算顶栏预算）。

### F8 应用侧（`contracts/viewport.rs` + `bridge/pump.rs` + `platform_open.rs` 本地时间）
1. **灰字呈现回执契约（`contracts/viewport.rs`）**：冻结 `GhostPresentKey` / `GhostPresentReceipt` 从 208 裁剪区到窗口帧回执的接口约定，显式区分“候选存在”与“已真实呈现”，未确认绘制不得抢占 Tab。
2. **217 延迟采样完整性与预算覆盖归约（`contracts/viewport.rs` & `bridge/pump.rs`）**：
   - 统一普通合并、边界强制 flush 与静默尾刷的 `RenderLatencySample` 采样，记录 `received_at` / `reduced_at` / `presented_at`（按窗口标识与可见内容关联，加流式汇总/丢弃计数接口供 217 导出，不再仅截断 2048 条）；
   - `pump.rs` 128 帧 / 2ms 预算**包含归约时间**：逐帧/小段归约，预算耗尽立即把剩余未处理帧保留在本地 FIFO 最前并让出 engine（隐藏窗下通过短 timer 继续驱动，不靠可能暂停的 RAF）。
3. **跨平台本地时间公共助手（`platform_open.rs`）**：提供 `local_now_ymd_hms()` 与 `unix_secs_to_local_ymd_hms(secs: i64)`（Windows 用零外部依赖 `extern "system"` `GetLocalTime`/`FileTimeToSystemTime`/`SystemTimeToTzSpecificLocalTime`，Unix 用 `libc::localtime_r`），供 `208`/`214`/`215` 直接复用。

### 顺手收口的 30 分钟微调（来自 `AUDIT_REPORT.md` 第五节）
- 无可用选区或有遮挡时条件释放 `q/a/b` 裸键绑定（避免无选区吞非输入区按键）；
- `shell/topbar.rs` 传入真实激活/最大化状态、标签显示可读会话标题（保留稳定 ID 作键）；
- `window/mod.rs` 校准 GTK4 诊断文案反映真实 tint/opaque、`shell/layout.rs` 抽屉消费 `GlassRole::Drawer` 材质令牌；
- `runtime.rs:260-279` 补齐无活跃 Core 时 `shutdown_core()` 返回值语义注释。

## 提交与回报
- 补齐覆盖 F1–F8 关键反例的单元测试（特别是：隐藏关后台恢复、草稿单写者+远端新建+批注阻断、背压保序不插队+耗尽保留载荷、搜索/尾页归属隔离、旧代恢复命令废弃、同键审批行刷新、标签补页不误删、字段级偏好不覆盖、640-759 右栏可达、归约预算让出）；
- 全量运行 `rustfmt --edition 2024 --check` 对所有修改文件确认 `exit=0`；
- 确认 `git status --short` 干净且 100% 落在 `crates/app-nsh/src/**` 内（**严禁运行 cargo**），提交干净 commit 至 `wo/205b-f1-f7-shared-prep` 并回报最新 HEAD SHA 与逐项整改摘要。
