# 独立代码审查报告：`R-205b`（Round 2 复核）

## 1. Conclusion

**`approve_with_notes`**（P0 = 0，P1 = 0；R1 的唯一 P1-1 已彻底根治并有端到端回归覆盖，P2-1/2/3/7 修复干净，无新引入 P0/P1。剩余仅为非阻断 P2/P3 备注，不阻止冻结与 Stage 2 扇出。）

---

## 2. Checked Scope & SHA

| 项 | 结果 |
|---|---|
| 复核对象 | `wo/205b-f1-f7-shared-prep` @ **`179514e52c814a3b3549d4cbc2ad229af4c38f34`**（`git rev-parse HEAD` 一致，提交信息 `fix(app-nsh): clear R-205b P1-1 cold-start right panel and P2-1/2/3/7`） |
| 上轮 SHA | `abf339bbf232a5c53dde019291d567c4d997becf`（R1 已审） |
| 基准提交 | `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`（未变） |
| 工作区 | `git status --short` **0 行**（工作树干净） |
| 冻结 Diff | 本地 `git diff base..179514e` 与 `REVIEW_DIFF_R2.patch` 逐字节一致（仅 BOM/CR 差异，剥除后 `diff` 无输出，`diff_exit=0`） |
| 白名单 | 全量差异仍 100% 落在 `crates/app-nsh/src/**`（27 文件，`grep -v` 无输出 → `WHITELIST_OK`）；本轮增量仅 5 文件：`bridge/dispatch.rs`、`bridge/reducer.rs`、`bridge/mod.rs`(仅 tests)、`shell/layout.rs`、`store/mod.rs` |
| 只读纪律 | 未改任何文件、未运行 `cargo`；编译/测试沿用主监督串行结果（rustfmt exit 0；`cargo test -p workbench-app-nsh` **70 passed / 0 failed / 0 ignored**；`cargo check --bins --tests` exit 0） |
| 复核方式 | 逐行审阅 `abf339b..179514e` 全部增量 + 回到 `crates/core/src/layout.rs` 与 R1 全量上下文做对抗式推演 |

---

## 3. P0 / P1 Findings

**无。** 逐项复核 R1 提出的问题如下：

### P1-1（F7 冷启动 1560/pending）— ✅ 已根治，无回归

- `store/mod.rs:467-481`：`None` 分支不再调用会写入用户意图的 `close_right_panel`，改为仅复位 `right_panel_narrow_suppressed=false` / `right_panel_user_open=None`，并在 `initial_width < 760` 时清 `active_drawer`；`right_open` 对 `None` 直接取 `false`（`484-491`）。
- `shell/layout.rs:60-65`：`compute_shell_metrics` 在 `!frame.is_drawer_mode && layout.right_panel_user_open.is_none()` 时强制 `right_panel_visible=false`，堵住 `LayoutState::metrics` 在 ≥1200 DIP 默认自动展示的旁路。
- 推演全部路径均自洽：
  - `1600 + pending + None` → `maybe_apply_cold_start_right_panel` 读 `user_override=None` → `should_auto_open=true` → `ensure_right_panel_visible` 写 `Some(true)` → clamp 不再生效 → 可见 ✓
  - `1440 + pending + None` / `1600 + 无 pending` / `Some(false)` → 保持关闭 ✓
  - `Some(true)`/`Some(false)` 与 CLI/用户操作不受 clamp 影响（`store/mod.rs:484` 的 `layout.metrics()` 仅在 `Some(_)` 分支使用）✓
  - `vw < 760` 抽屉：`is_drawer_mode=true` → clamp 跳过，`active_drawer` 控制，`OpenRightRoute` 仍可达 ✓
  - `CloseRightPanel` 写 `Some(false)`，宽屏缩放不再自动重开 ✓
  - 全仓库 `layout.metrics(` 仅剩 `shell/layout.rs:59`（含 clamp）与 `store/mod.rs:484`（`Some(_)` 专用），无绕过点 ✓
- 回归测试 `p1_1_cold_start_1560_pending_auto_opens_right_panel_end_to_end`（`bridge/mod.rs:2136-2275`）走**真实 `UiStore::new` → `InitialStateLoaded`** 全链路，含 4 组正反用例（1600+pending / 1440+pending / 1600+无 pending / 1600+`Some(false)`），并同时断言信号与 `compute_shell_metrics` 结果，正好补上 R1 指出的"纯函数测试绕过真实路径"缺口。

### P2-1（早期 return 跳过 `NotifyObservers`）— ✅ 已修

- `bridge/reducer.rs` 内 `reduce` 已无任何 `return;`（`awk` 扫描 `pub fn reduce` 至 `fn maybe_apply_cold_start_right_panel` 区间 0 命中）。
- `ThreadSelected`（295-351）、`ThreadTailPageLoaded`（342-385）、`SearchResults`（388-419）、`Older/NewerTranscriptPageLoaded`（420-456）、`RemoteThreadOpened`（1192-1240）全部改为 `if/else`，语义与 R1 等价（LibraryInspector 分支仍对 `consumer==LibraryInspector` 整段短路，仅线程匹配时写入 transient），末尾 `NotifyObservers` 恒定执行。
- 测试 `p2_1_p2_3_...` 断言 3 条事件（含 stale `SearchResults`）后 observer 计数 == 3 ✓。

### P2-2（退出未确认草稿记录与回退）— ✅ 已修（1 处 P3 备注）

- `bridge/dispatch.rs:377-410`：`try_send` 失败回退 `dispatch_core_command(SaveDraft)`（`shutdown_closing` 已对 `SaveDraft` 放行），仍失败则记 `unsent_keys`，退出期写入 `transient.startup_error`；无借用冲突（`model`/`dirty_draft_owners` 借用均在 `dispatch_core_command` 之前释放）✓
- `bridge/dispatch.rs:456-504`：`Ok(true)` 才视为确认；`Ok(false)`/`Disconnected`/超时分别带原因入 `unconfirmed` 并写入 `transient.startup_error`（通过 `ui.app_owner.run(|| use_context::<Rc<UiStore>>())` 取 `Weak`，无强引用环、无 panic 风险，测试/无 context 场景安全降级为 None）✓
- **P3 备注**：非 engine 回退分支（`on_app_quit` / 测试，`dispatch.rs` 尾部 `rx.recv_timeout` 处）仍忽略确认结果；该路径仅在 OS 强退/无引擎时走，可留待后续。

### P2-3（`LatestSelectionTarget::NewThread`）— ✅ 已修

- `store/mod.rs:144-179` 改为枚举 `Thread{..} | NewThread{generation}`，附 `matches_local`/`matches_remote`。
- `dispatch.rs:750-752` `NewThread` 意图写入 `Some(NewThread{..})`；`reducer.rs` 三处判定改用 `matches_local`/`matches_remote`，`NewThread` 下迟到的 `ThreadSelected`/`ThreadTailPageLoaded`/`RemoteThreadOpened` 一律按过期处理，不再抢 `active_thread_id` ✓
- `ThreadCreated` 仍无条件应用（新建会话后必须落焦点），语义正确 ✓
- 测试断言 `NewThread` 后 `active_thread_id == None` 且迟到事件不夺焦点 ✓

### P2-7（死变体 `EffectRequest::Tray`）— ✅ 已修

- `bridge/reducer.rs` 删除该变体与 `use crate::window::TrayCommand;`；全仓库无 `EffectRequest::Tray` 残留（`TrayCommand` 仅剩 `pump.rs` 的托盘泵正常用法）✓

---

## 4. P2 / P3 Notes（非阻断）

1. **R2-1（新，P2）抽屉打开后拉宽窗口会关闭右栏**：`crates/core/src/layout.rs:785-793` 的 `ensure_right_panel_visible(vw<760)` 只置 `active_drawer=Some(Right)` 而不写 `right_panel_user_open`，配合 R2 新增的 `shell/layout.rs:60-65` clamp，在 680 DIP 打开抽屉后拉宽到 ≥760 会变为关闭（R1 前在 ≥1200 会转为停靠）。这是"用户明确打开过右栏"的意图未记录所致，属 UX 细节；若要在冻结前收口，可在 `dispatch.rs` 的 `OpenRightRoute` 中当 `vw < 760` 时同时置 `right_panel_user_open = Some(true)`（不影响抽屉本身判定），或留待 217 实测确认。
2. **R2-2（新，P3）**：`flush_all_dirty_drafts` 回退走 `dispatch_core_command` 时，若在**非退出**路径（切会话/隐藏托盘）再次遇到背压，会弹出"核心命令队列繁忙…暂存 SaveDraft"Toast；属可见且可重试的行为，仅提示退出期以外可能出现该提示。
3. **R1 遗留 P2（未要求本轮处理，状态不变）**：`protect_row` 无生产调用点（207/210 需显式调用）；`focus_consumers` 尚无生产注册（Stage 2 分工）；右栏/顶栏/Rail 仍随徽标/resize 重挂载（`layout.rs` 内 `workspace::mount` 读徽标信号）；`mark_render_latency_presented(_for_window)` 与 `ghost_presented_receipt` 无生产调用者（`presented_at` 暂恒 `None`）；`bridge/pump.rs:137` 延迟打点在归约循环内逐帧取样；`render_window_controls(..., true, ...)` 的 `resizable` 常量。
4. 冻结 Diff 首行带 UTF-8 BOM（`REVIEW_DIFF_R2.patch`），与 `git diff` 内容一致，仅为文件编码痕迹。

---

## 5. F1–F8 Closure Matrix（Round 2 最终）

| 项 | 状态 | 关键依据（含 R2 增量） |
|---|---|---|
| **F1** | ✅ 闭合 | `main.rs:84-85` 仅 Windows 双击；`shell/mod.rs:296-309` 根单一 `effect` 独占 `set_tray`/`set_quit_mode`（全仓仅此与 `window/tray.rs` 调用 `set_tray`）；`dispatch.rs:1184-1208` 隐藏态关 1002 先恢复主窗再撤托盘 |
| **F2** | ✅ 闭合 | `intent.rs:44-90` 完整 `DraftMutation`/`DraftSubmitSource`；`dispatch.rs:522-640` 单写者+版本校验；`reducer.rs:423-436`+`store/mod.rs:604-637` `DraftSaved` 确认水位；`build_submit_command` 分离 Direct/Queued/Steer + `CreateRemoteThread` 校验；`ports.rs:145-215` `PreflightReviewPort` fail-closed |
| **F3** | ✅ 闭合 | 背压因果保序、耗尽保留完整载荷+手动重试/取消、Toast 文本按钮+`prune_expired`、`Weak<UiStore>`+根 owner 定时器、统一异步退出（封命令→刷流→全脏草稿 `SaveDraft`→等匹配 `DraftSaved` ≤250ms→撤托盘→`request_shutdown`→后台 `shutdown_core`→`desktop::quit()`）；R2 补齐未确认草稿显式记录与 `SaveDraft` 背压回退 |
| **F4** | ✅ 闭合 | 搜索/分页/选择归属分流（Palette 不污染侧栏）、非活动回退不抢焦点、`RecoveryCommand{generation,target}` 入队+派发双校验、新代 `Lagged` 清旧代、失败可见退出、6s 首快照看门狗查 `is_running()`；R2 修 `NotifyObservers` 漏通知 + `NewThread` 空态判定 |
| **F5** | ✅ 闭合 | 真实 `item_id` 精确 bump（`InteractionResolved`/`TurnStopped`/远端 interaction/同键页替换）、`viewing_archived_thread` 支持、`bump_*` 不为未访问历史行建槽、`CardTargetContext` 接入 `CardRenderPort`、`MessageHostContext`+`RevealAnnotationRequest{host_id}` 冻结 |
| **F6** | ✅ 闭合 | `empty_for_persistence()`、标签补页后统一校准+新开标签对称写回、字段级 `UiPreferencePatch`、Settings 真实 `WindowRef`+挂载确认+聚焦复用+`214` Esc/`mod+w` 预留、5s 采样门控与摘要变化过滤、`theme_mode` 单一来源 |
| **F7** | ✅ 闭合 | 640–759 抽屉可达、CLI `--tab`、**1560/pending 冷启动自动展开已真正接线**（R2 P1-1）、三栏核心槽稳定宿主、全窗模态宿主+统一 Esc/Shortcut 阻断、共享文件 11 处 `<15px` 清零；余 R2-1 抽屉拉宽细节为 P2 |
| **F8（应用侧）** | ✅ 闭合 | `GhostPresentReceipt` 区分候选/已呈现、`RenderLatencySample` 三路统一+窗口归属+流式汇总/丢弃计数、`pump.rs` 128 帧/2ms 预算含归约时间且余帧 FIFO 最前让出、`platform_open.rs` 跨平台本地时间助手 |
| **30 分钟微调** | ✅ 闭合 | 裸 `q/a/b` 条件绑定、真实激活/最大化+可读标题、GTK4 文案+`GlassRole::Drawer`、`shutdown_core` 注释 |

---

### 最终裁决与放行说明

- **裁决：`approve_with_notes`**（P0/P1 清零；R2-1 与遗留 P2 均不阻断）。
- **核验 SHA：`179514e52c814a3b3549d4cbc2ad229af4c38f34`**，基准 `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`，冻结 Diff `REVIEW_DIFF_R2.patch` 与提交内容一致。
- 建议 S 在冻结提交中登记该 SHA、公共文件散列与白名单（`crates/app-nsh/src/**` 27 文件），并把 R2-1 与遗留 P2（`protect_row`/`focus_consumers`/延迟打点/窗口帧回执）写入 207/210/216/217 的前置约定；本裁决仅针对上述 SHA，未运行编译/测试/GUI，运行期结论以主监督串行实证为界。
