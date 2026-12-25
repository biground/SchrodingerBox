REVIEW 213 caa135ed3232c88696ee11c725aabafaf760b4de approve_with_notes

# WO-213 Round 2 增量对抗性复审报告

- 工单：`213` — Wave 2B `Ctrl+K` 五域命令面板与本地会话导入（`features/commands/**`）
- 审查人：R-213（Round 2，增量复审）
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213-feature-commands`
- 分支 / HEAD：`wo/213-feature-commands` @ `caa135ed3232c88696ee11c725aabafaf760b4de`（前序 R1 被审 SHA：`12c03b51c5804dee1ee19c066d6b063ebc8a67b2`）
- 冻结基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 复审范围：`.workorders/213/REVIEW_DIFF_R2_INCR.patch`（1,955 行；4 文件 `+1261/-215`）及 worktree 中 `crates/app-nsh/src/features/commands/{mod,palette,import_modal,tests}.rs` 全量终态；对照 `third_party/nsh/{nsh-core,nsh-base,nsh-platform-windows,nsh-platform-linux,nsh-platform-macos}` 关键按键/所有权/清理实现，以及 `crates/app/src/layout/events.rs` 基线行为只读核查。
- 合规声明：本次复审**只读**；未修改任何业务源码；**未运行 `cargo` / `rustc`**（仅 `git` / `rg` / `sed` 只读命令）；已复核 `git diff --name-status 209552c5..caa135ed` 严格 4 文件且零触碰 42 份冻结父文件，worktree `git status --short` 干净。主监督 S 报告的 `rustfmt=0`、`cargo check=0`、3 次 `cargo test (113 passed; 0 failed)` 作为事实引用，本报告不重复执行。

---

## 0. 结论摘要

- **P0：无**。
- **P1：0 项（R1 的 P1-1 / P1-2 / P1-3 均已真实闭环并有实质回归测试，未发现修复引入新的阻断缺陷）**。
- **R1 高价值 P2：已修并复核通过**——P2-1（选中行滚动跟随）、P2-2（导入中 Esc/入口锁）、P2-4 主要部分（优先复用 `focus_consumers` 冻结端口）、P2-5（自定义入口改走标准意图并即时切 scope）、P2-6（`skipped_samples` 与当前工作区路径展示）、P2-7（Toast 文案/色调 1:1）、P2-8（静态守卫收窄增强、死字段删除、overlay 尺寸响应式）。
- **R2 残留 P2（非阻断，详见 §3）**：R1 P2-3 背压/断连/离线状态锁死未修（且导入中 Esc 被锁后，`importing` 锁死会变成弹窗无法关闭的软锁）；P2-4 剩余 Custom 动作（模型/思考/agy 菜单、文件预览、注册命令执行）在冻结基线仍无消费方；关闭类命令的焦点恢复细节；滚动状态跨外层 dynamic 重渲染的边界；`open_palette_scope` 退出命令模式的空查询重算；新增预览行混用 `code_font_px`（栏目标签与路径同排 13px 风险）；Modal `on_key_with` 真实 OS 注册/清理路径无自动化测试覆盖（`try_os()` 门禁），建议 Windows 实机冒烟一次。

裁决：**`approve_with_notes`**。可以合入主干进入下一阶段；建议在集成/后续小修中处理 §3 的 P2 事项（优先 R2-P2-1 与 R2-P2-2 的跨单动作对齐）。

---

## 1. R1 P1 闭环逐项复核

### P1-1 聚焦期 `Up/Down` 导航、首次 `Esc` 关闭与焦点恢复 —— 已闭环

**修复证据：**
- 新增统一按键路由 `handle_palette_key_input`：`palette.rs:1773-1841`。它保留 `palette_open && !is_composing` 门禁、`Ctrl/Alt` 直通、上下回绕、Enter 接受、`Dismiss => UiIntent::DismissOverlay(OverlayDismissTarget::CommandPalette)`（`1833-1837`，复刻父壳 Esc 目标，不重复注册根快捷键；关闭同步调用 intent handler，palette 状态立即 `open=false`，见 `mod.rs:427-432`）。
- 新增模态期 `When::Always` 局域快捷键：`palette.rs:1848-1930`（`up`/`down` 带 `repeat:true, for_focus:true`，`enter` 带 `for_focus:true`，`escape` 均 `KeyScope::Window + When::Always`），在 `render_command_palette_overlay` 中安装（`palette.rs:1951`）；输入框 `on_submit`/`on_key_press` 与卡片 `on_key_down` 全部改走同一路由（`palette.rs:2233-2245`、`2291-2312`）。
- 导入弹窗：`handle_import_modal_escape`（`import_modal.rs:462-476`）统一处理 `!open/is_composing/importing` 门禁并派发 `DismissOverlay(ImportSessionsModal)`；搜索输入 `.on_key_press("escape")`（`import_modal.rs:1120-1127`）与同款模态期 `When::Always` 绑定（`import_modal.rs:487-504`）双通道兜底。
- 关键机制核对（只读源码）：
  - `When::Always` 必要性已与 `nsh-core/src/keymap.rs:486-497, 813-818, 1135-1142` 对齐：`When::Auto` 对 `Escape/Enter/Up/Down` 解析为 `in_text=false`，编辑态会被跳过；`When::Always` 才在聚焦原生输入时命中。
  - 跨平台优先级核对：Windows `input::key` 先 `keymap::key`（`nsh-platform-windows/src/input.rs:2169-2178`），且 keymap 在 `composing_focused_in` 时整体让路（`windows/keymap.rs:69-71`）；Linux `key_focus::press` 先 `ime_composing` 后原生输入走 `keymap::claims`（`linux/key_focus.rs:628-632, 688-720`）；macOS 本地事件 monitor 先 `keymap::pressed`（`macos/keyboard.rs:134-165`）且 `focus_in` 对 composing 返回 false（`macos/keymap.rs:89-91, 177`）。因此修复后 Windows/Linux/macOS 的聚焦期 Up/Down/Enter/Esc 均先由绑定/输入路由消费，IME 组词期间不被抢占，且不会在 Windows/Linux 落入原来的“只让输入框失焦”路径。
  - 绑定生命周期核对：`on_key_with` 的 cleanup 注册在 `Owner::current()`（`nsh-core/src/element/ambient.rs:2134-2135, 2158-2165`）；overlay 由 `shell/overlays.rs:104-135` 的 `dynamic` 区域渲染，动态区域每次 run 使用 `run_owner()` 并将 cleanup 挂在 region 绑定/effect 节点上，rerun 前先执行 cleanups 再跑新 run（`nsh-core/src/element/flow.rs:100-133` + `reactive/tests.rs:553-569` + `reactive.rs:1590-1616`）；`create_root` 继承上下文（`reactive.rs:590-606`），故 `KeyScope::Window` 仍绑定到主窗而非退化为 app 级。palette 关闭/切换为 import 时 `overlay_rev` 触发 shell `command_modal_host` 重跑（`active=false` 或换模态），旧 run owner 被 dispose，`up/down/enter/escape` 绑定随之注销，不会在面板关闭后继续吞掉输入框或设置窗按键。
- 焦点恢复：非关闭型接受（`LoadMoreThreads`）与键盘/鼠标行激活后，若 palette 仍打开则重新 `focus()` 输入框（`palette.rs:1825-1831`、`2653-2659`）；`on_key_with` 绑定复用了同一 `input_ref`。测试 `tests.rs:910-1003` 覆盖聚焦期 ArrowDown/Up 立即移动、IME composing 直通、首次 Esc 关闭并落到 `DismissOverlay(CommandPalette)`、LoadMore 保持打开并派发第 1 页、Import 空闲 Esc 关闭 / composing 拦截。
- 静态红线守卫同步更新：`tests.rs:845-890` 改为禁止全局 `mod+k` / `KeyScope::App` / mod.rs 任何 `on_key(`，并要求各文件 `on_key_with("escape"...` 必须带 `When::Always`，与“禁止重复根快捷键 + 允许模态局域绑定”的新实现自洽。

**结论：** R1 指出的 Windows/Linux Up/Down 完全无响应、三平台首次 Esc 只失焦不关闭、卡片兜底收不到键、LoadMore 后焦点丢失等问题均已在实现层闭环。

### P1-2 `SearchThreads` 错误隔离（Sidebar/旧查询不再污染 Palette）—— 已闭环

**修复证据：**
- `PaletteAwaitingSearch` 新增 `dispatched: bool`（`palette.rs:773-780`），新请求初始 `dispatched=false`（`palette.rs:879-885`），`mark_awaiting_dispatched` 仅在 `(query,page)` 匹配时置 true（`palette.rs:891-900`），由 `dispatch_palette_search(cx,state,query,page)` 在真正派发 `UiIntent::SearchThreads` 前统一标记（`palette.rs:1157-1171`）；所有派发路径（open 同步派发 `mod.rs:238-240`、debounce 任务/同步 `palette.rs:1241-1249`、分页 `palette.rs:1288-1290`）均改传 `state`。
- 新增 fail-closed 归因谓词：`coordinator_has_palette_search` 检查 `in_flight / pending_dispatch / queued_palette`（`mod.rs:144-156`）；`should_clear_palette_awaiting_on_search_error` 仅在同时满足“palette 打开 + awaited 已 dispatched + 协调器无任何 Palette 请求”时才允许清锁/报错（`mod.rs:158-176`）。
- 观察器错误分支在释放 borrow 后求值（`mod.rs:401-413`），避免 RefCell 重入；side-bar 错误且 Palette 请求被 reducer 提升为 `pending_dispatch`、或旧查询报错而新查询仍在 debounce 未派发时，Palette awaited 均保留，合法 `SearchResults` 可正常通过 `apply_search_page`（`palette.rs:901-912`）。
- 回归测试 `tests.rs:1004-1173` 覆盖三场景：Sidebar 在飞 + Palette 排队 → Sidebar Error 后 Palette 合法结果落地且无错误串入；旧查询 `a` 报错时新查询 `ab`（未派发）awaiting 保留并最终落地；Palette 自身派发请求失败且协调器无残留 Palette 请求时正常解锁并显示 `fts5 malformed MATCH`。

**结论：** R1 的跨 consumer/跨请求串台与“合法结果被 `awaiting_request=None` 丢弃”缺陷已消除，代码与测试一致。

### P1-3 `LocalSessionsImported` 自动关窗并打开首个导入会话（`import_origin_thread_id` 消费）—— 已闭环

**修复证据：**
- 观察器 `CoreEvent::LocalSessionsImported`（`mod.rs:358-385`）：先取 `first_imported_tid` 与 `import_origin_thread_id.take()`（`359-364`），在 reducer 已更新 model 后比较 `active_thread_id == origin_tid`（`365`），应用 `apply_import_outcome`（`366-369`），Toast 改用 1:1 `format_import_outcome_toast_with_tone`（`370-371`，实现于 `import_modal.rs:97-146`，文案/色调与基线 `crates/app/src/layout/events.rs:2194-2233` 对齐）。
- 满足 `failed_count == 0 && imported_count > 0 && user_stayed_on_origin` 时通过 `emit_obs` 派发 `UiIntent::CloseImportModal` 与类型化 `UiIntent::SelectThread { host_id: None, shared_workspace_id: None, thread_id, target_seq: None }`（`mod.rs:374-385`），未走 `DispatchCore` 绕过恢复跟踪。
- `submit_import_selected_sessions` 在派发前写入 `import_origin_thread_id = origin_tid`（`import_modal.rs:372-381`），匹配基线 `take()` 语义；`caa135e` 额外清理了 re-entrant dispatch 前的 RefCell borrow（`mod.rs:452-493`、`palette.rs:2364-2368`）。
- 回归测试 `tests.rs:1175-1337` 双方向验证：用户在 `thr-origin` 未切走 → origin 被 `take()`、弹窗自动关闭、派发 `SelectThread(thr-imported-first)`；导入中手动切到 `thr-other` → 不自动关闭、不派发 `SelectThread` 劫持当前会话。

**结论：** R1 的 1:1 行为断链与死字段问题已完整修复。参考基线附带的 `dispatch_search_now(0)` 侧栏刷新（`events.rs:2189-2192`）在 NSH 侧由 reducer `apply_local_sessions_imported` + 206 侧栏集成承担，列为下述残留 P2 观察项，不阻断。

---

## 2. R1 高价值 P2 闭环复核

1. **P2-1 选中行滚动跟随（已修，带边界说明）**：新增纯函数 `compute_palette_scroll_target` 与常量（`palette.rs:1715-1771`），`scroll()` 改为持久 `scroll_ref` + `on_scroll` 记录 `offset.y`（`palette.rs:2165-2190`，`ElementRef::scroll_to` 存在：`nsh-core/src/element/element_ref.rs:618-624`），`ui_rev` 驱动的 `effect` 在选中项变化时滚动到可视区（`palette.rs:1953-1992`），行点击保留输入焦点（`2653-2659`）；单测 `tests.rs:1340-1355` 覆盖上滚/下滚/回顶三向纯计算。边界：外层 `command_modal_host` dynamic 因 `overlay_rev` 重跑时 `scroll_y` Cell 会重置为 0（`palette.rs:1946-1947`），若滚动节点被 NSH 复用保偏移，可能出现一次偏移估算偏差；误差项 `PALETTE_ERROR_BANNER_H_PX = 48` 为近似高度（`palette.rs:1719`）。均属后续打磨。
2. **P2-2 导入中 Esc 锁（已修，并升级了锁覆盖）**：`handle_import_modal_escape` 对 `importing` 返回 false（`import_modal.rs:462-476`）；`DismissOverlay(ImportSessionsModal)` 处理器在 `importing` 时恢复 `overlays.import_sessions_open=true` 并 bump `overlay_rev`（`mod.rs:434-441`）；`open_palette_scope` 同样拒绝打断在途导入（`mod.rs:465-468`）；测试 `tests.rs:1340-1376` 覆盖模态 Esc helper、DismissOverlay 意图与 `open_palette_scope` 三条路径均保持打开且 `importing==true`。与参考 `crates/app/src/layout/compose.rs:4572-4577` / `view.rs:1190-1197` 守卫一致。
3. **P2-4 焦点动作端口复用（主要路径已修，剩余项见 §3）**：`FilterSidebar`/`FocusComposer` 先调用冻结端口 `focus_consumers.focus_region(Sidebar/Composer)`，仅在端口返回 false（无消费者/失败）时才回退旧 Custom 意图（`palette.rs:1347-1375`）；测试 `tests.rs:1377-1414` 注册真实 focus 消费者并断言零冗余 `Custom`。
4. **P2-5 自定义入口规范化（已修，带小边界）**：`open_import_modal` 改为在 palette 打开时先 `emit(ClosePalette)` 再 `emit(OpenImportModal)`（`mod.rs:452-463`），从而复用 reducer 的 Palette 搜索失效/transient 清理；`open_palette_scope` 在 palette 已打开时直接 `set_scope` 并即时清空 `pending_palette_scope` / 命令模式 query（`mod.rs:465-493`）；测试 `tests.rs:1416-1458` 验证 `palette_generation` 递增等有效作废、transient 清空、已打开切 scope 立即生效且 pending 为空。
5. **P2-6 `skipped_samples` / 当前工作区路径可见（已修，字号细节见 §3）**：过滤栏在 `only_current_workspace` 激活时展示 `当前工作区过滤：{path}`（`import_modal.rs:785-809`）；跳过提示追加最多 2 条样本摘要（`import_modal.rs:1180-1195` 并在提示块内渲染）。`code_font_px` 下限 13px；栏目标签混排的 15px 铁律边界记入 §3。
6. **P2-7 Toast 1:1 对齐（已修）**：`format_import_outcome_toast_with_tone`（`import_modal.rs:97-141`）与基线 `events.rs:2194-2233` 五种分支的 `(ToastTone, 文案)` 一致（成功含跳过 / 纯成功 / 部分失败 Info / 全失败 Error / 全重复 Info），观察器直接使用其返回值（`mod.rs:370-371`）。
7. **P2-8 静态守卫/死状态/响应式尺寸（已修）**：删除 `last_seen_scan_count`（原 `mod.rs:65/323-324` 已无）；palette/import 卡片宽高、顶部偏移与列表最大高度均改为绑定闭包读取 `viewport_width/height` 信号（`palette.rs:2210-2226, 2350-2353`、`import_modal.rs:1030-1040, 1496-1504`）；静态守卫新增 mod.rs 零 `on_key*` 断言、`KeyScope::App` 禁止、`on_key_with("escape"` 必须 `When::Always`（`tests.rs:830-908`）。

---

## 3. R2 残留 P2（非阻断建议）

### R2-P2-1（R1 P2-3 未修，且被 active-import 锁放大）背压耗尽/断连/离线时状态锁可卡死，导入中会变成弹窗软锁
- 证据：`rescan_local_sessions` / `submit_import_selected_sessions` 仍用乐观锁 `scanning/importing=true`，只靠 `CoreEvent::Error("ScanLocalSessions"/"ImportLocalSessions")` 或结果事件解锁（`import_modal.rs:341-386`、`mod.rs:389-400`）。
- 桥接层：`ScanLocalSessions` 是 idempotent 命令（`bridge/dispatch.rs:63-88`），重试耗尽走 idempotent 丢弃分支，不进 `exhausted_backpressure` 也不发 `CoreEvent::Error`（`dispatch.rs:1180-1189` 等）；`ImportLocalSessions` 为非幂等，耗尽后进入 `exhausted_backpressure` 仅弹背压 Toast（`dispatch.rs:1185-1189, 1347-1365`），同样不以 `CoreEvent::Error("ImportLocalSessions")` 回调本域；Palette 搜索的 read slot 在断连/耗尽时经 `fail_all_reads_on_disconnect`（`dispatch.rs:302-326`）/`on_read_track_released`（`514-566`）释放但也不发 `CoreEvent::Error`，`awaiting_request` 不会被清（`palette.rs:895-896` 使 `rows()` 早退为空）。
- 影响：极端背压/核心断开下 `scanning` 或 `importing` 可能长期为真；由于 P2-2 已把导入中的 Esc/关闭×/遮罩/自定义切换全部锁住，`importing` 卡死时整个弹窗将无法由用户关闭，Palette 搜索则可能长期显示“搜索中…”。离线模式（`core.is_none()`）下重新扫描/导入按钮仍会静默无效果（`import_modal.rs:353-355, 383-385` 派发被忽略）。
- 建议：监听/桥接 `exhausted_commands_rev`、`transport_disconnected`、`pending_backpressure` 或在命令状态观察协调器 `last_error` 解锁；为 `scanning/importing` 加超时或显式取消路径；`!has_core` 时禁用/提示按钮。

### R2-P2-2（R1 P2-4 剩余）模型/思考/agy 菜单、文件预览与注册命令执行的 Custom 契约仍无冻结消费方
- `SelectModel` / `SelectThinking` / `SelectAgyMode` 仍派发 `Custom { domain:"composer", action:"open_model_picker"/"open_thinking_picker"/"open_agy_mode_picker" }`（`palette.rs:1376-1400`）；`PaletteRow::File` 仍派发 `Custom { domain:"workspace", action:"open_file_preview" }`（`palette.rs:1590-1609`）；注册命令仍派发 `Custom { domain:"palette", action: spec.id }`（`palette.rs:1528-1533`）。冻结 `contracts/` 未定义这些动作，当前基线其他 features 仍为占位 stub，无任何 handler 消费，集成前仍为空转。
- 建议：在跨单集成说明/契约中登记这些 action/载荷并与 208（模型/档位/agy 菜单）、211（文件预览）、各注册命令来源对齐；至少保持已验证的 `focus_consumers` 模式作为可替换路径。

### R2-P2-3 关闭类命令的焦点语义与“向即将卸载的输入框 focus”
- `handle_palette_key_input` 的 `AcceptSelected` 在 `accept_palette_row` 后以 `state.palette.borrow().open` 判定是否回焦（`palette.rs:1825-1831`）；行点击同理（`palette.rs:2653-2659`）。对会派发 `ClosePalette` 的命令，`state.palette.open` 要等 `overlay_rev` 效果触发 `sync_overlay_transitions` 才置 false，事件回调期间通常仍为 true，于是会先 `input_ref.focus()` 即将卸载的输入，再关闭弹层，可能丢失期望的落点焦点。另外关闭弹层后未恢复打开前焦点（NSH 冻结端口暂无 restore-focus 能力）。
- 建议：仅在确定保持打开的行（如 `LoadMoreThreads` 或 `Dismiss` 之外的非关闭动作）回焦，或先判断 `ui.overlays.palette_open` / 目标行类型；后续接入焦点栈再恢复先前焦点。

### R2-P2-4 滚动跟随的集成边界与测试覆盖
- `scroll_y` 每次 `render_command_palette_overlay` 重置（`palette.rs:1946-1947`），而外层 `command_modal_host` dynamic 会因 `overlay_rev`（如 SearchResults 送达，`reducer.rs:590-595` 标记 `dirty.overlay`）整体重跑；若 `scroll()` 节点被协调复用保留真实偏移，`compute_palette_scroll_target` 可能按 0 基准计算一次滚动；`PALETTE_ERROR_BANNER_H_PX=48`（`1719`）为估高。建议实现侧用持久状态保存 scroll offset 或由滚动节点回读，并以行为/视觉测试验证一次“搜索刷新后继续按 ↓”。

### R2-P2-5 `open_palette_scope` 退出 `>` 命令模式未执行空查询重算
- `mod.rs:477-485` 在已打开且处于 `>` 模式时仅 `set_scope(scope)` 并清空 `palette_query_sig`，未像 Tab/正常切换那样调用 `on_palette_query_changed(cx, state, String::new())`（`palette.rs:1798-1799`），因此不会在 `model.filter.is_active()` 时重新派发空查询搜索，且 `threads/results_by_thread` 仍保留进入命令模式前的旧结果；影响很小但与常规路径不一致。

### R2-P2-6 新增预览行将中文栏目词与路径/样本同用 `code_font_px`
- `import_modal.rs:803-807` 的 `当前工作区过滤：{ws_path}` 与 `import_modal.rs:1190-1194` 的 `样本：{preview}` 整串使用 `code_font_px` + mono（可能 13px）。按铁律“UI 中文说明 >=15px、仅路径/ID 代码片段 >=13px”，建议把栏目词（“当前工作区过滤：”“样本：”）拆成 15px UI 文本，仅路径/文件名用 13px mono；静态守卫只检查字面 `px(N)`，不会拦截 helper 混用。

### R2-P2-7 建议补一处实机冒烟与守卫加固
- 由于 `install_palette_modal_keybindings`（`palette.rs:1853`）与 import Escape 绑定（`import_modal.rs:489`）在 `try_os().is_none()` 时跳过，113 个 headless 单测覆盖的是共享路由函数与状态机，未真实执行 NSH 全局 keymap 注册/清理；建议在 Windows 实机做一次冒烟：聚焦面板输入→Up/Down/Enter/首次 Esc、切换/关闭面板后确认方向键与 Esc 已归还 composer/设置窗、以及导入中 Esc 被拦截。
- 静态守卫目前只强制 `on_key_with("escape"` 使用 `When::Always`（`tests.rs:883-888`），建议对 modal 文件中的 `up`/`down`/`enter` 绑定同样断言 `When::Always`（防未来回归成 R1-P1-1）。参考基线导入后侧栏搜索刷新 `dispatch_search_now(0)`（`events.rs:2189-2192`）待 206 集成确认。

---

## 4. 复审结论与门槛

- R1 三项 P1（P1-1 键盘路由/首次 Esc/焦点、P1-2 SearchThreads 错误隔离、P1-3 导入成功自动关窗/打开首项）均已给出**根因级修复 + 针对性回归测试**，代码与 NSH 平台/框架语义核对一致；无新 P0/P1 或红线违规（白名单严格 4 文件、零冻结父文件改动、无重复根快捷键、无自建 Toast、无 <15px 字面 UI 字号、无按 token 行信号订阅）。
- 裁决：`approve_with_notes`。R2 残留均为非阻断 P2，建议后续集成或小修单处理，首推 R2-P2-1（背压/断连状态解锁，避免导入软锁）与 R2-P2-2（跨单 Custom 动作对齐）。
