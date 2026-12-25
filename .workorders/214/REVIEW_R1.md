# WO-214 — R-214 Round 1 独立代码审查报告

- **工单**：`214` — Wave 2C 独立设置窗口主壳与 5 核心设置页（`features/settings_shell/**`）
- **Worktree**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__214-feature-settings-shell`
- **分支**：`wo/214-feature-settings-shell`
- **冻结基线 SHA**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **被审提交 SHA**：`65acc71eda9fb1884081f3d430000424b7731b71`
- **审查方式**：只读核查全部 10 个源码/测试文件、`REVIEW_DIFF_R1.patch`、冻结父契约（`contracts/ports.rs`、`contracts/intent.rs`、`bridge/dispatch.rs`、`store/signals.rs`、`shell/mod.rs`、`theme/*`）以及基线 `crates/app/src/settings/**`。**未修改任何业务源码，未运行 `cargo` / `rustc`**；编译与测试结论引用主监督 S 已记录事实，并用 `git diff --name-status` 复核变更集。

---

## Verdict: `request_changes`

**P0：0 项；P1：2 项；P2：10 项。**

红线基础项（白名单纯净、3 组 8 页导航与 215 委派、字段级 Patch 零全量覆写、`SB_APP_VERSION`、30 域内 15px 下限、零原始 token 订阅、关闭拦截器注册与优先级链）总体落实质量较高，5 个核心页与基线业务覆盖度高。但存在 2 个必须在下一轮修复的 P1 级问题：

1. **P1-1**：自定义引擎路径非法时仍被设置为“已保存/成功”，吞掉 `set_harness_binary_override` 的校验错误，与基线 1:1 行为不一致；
2. **P1-2**：Settings 局部状态通过 `thread_local` 全局表跨窗口关闭保留，生产路径永不清理，违反 `DECISION-MEMO §6.4`「关窗后只保留权威模型，重开按现值派生」，并带来脏表单/确认框/IME 标志残留。

---

## P1 级问题（必须修复）

### P1-1　非法自定义 Harness 可执行路径被误报“已保存”，校验 Err 被吞掉

**证据（带行号）**
- `crates/app-nsh/src/features/settings_shell/engines.rs:1509-1546`（`save_harness_binary_path`）：无条件派发 `UpdatePreferencePatch(HarnessBinaryOverride { .. })`，随后把草稿改写为清洗后的输入、`refresh_engine_probes`、`clear_feedback`、`mark_inline_check`（按钮显示 `✓ 已保存`），并 `show_toast(ToastTone::Success, "已保存 … 自定义路径…")`。全程没有检查路径是否被接受。
- `crates/app-nsh/src/bridge/dispatch.rs:3892-3894`：`UiPreferencePatch::HarnessBinaryOverride` 分支 `let _ = set_harness_binary_override(harness, path);` 丢弃 `Result`。
- `crates/app-nsh/src/theme/preferences.rs:2437-2464`：`set_harness_binary_override` 对非空路径校验 `workbench_core::process::discovery::executable_file(candidate)`，不通过时返回 `Err("…自定义路径不存在或不是可执行文件…")` 且不写入偏好。
- 基线对照：`crates/app/src/settings/mod.rs:3023-3056` 对 `Ok(saved)` / `Err(err)` 分支处理，`Err` 时设置 `feedback = Some((true, err))`，绝不显示成功 Toast 或 `✓ 已保存`。

**用户可见后果**
- 用户输入 `C:\not-exist\codex.exe`（或不存在的 POSIX 路径）点击「保存路径」：
  - 偏好未改变（`preferences` 仍是旧值），但草稿被改成非法路径；
  - 内联 `✓ 已保存` 与成功 Toast 同时出现（`engines.rs:1534-1546`）；
  - `has_unsaved_edits` 因草稿与偏好不一致立刻变为 `true`（`state.rs:770-774` + `state.rs:310-350`），Engines 导航项出现脏点，关闭窗口反而提示未保存修改，与“已保存”提示自相矛盾；
  - 校验失败原因完全丢失，用户无从修正。

**修复要求（均在本单白名单内）**
- 在 `save_harness_binary_path` 内保存前用与 `set_harness_binary_override` 相同的 `executable_file` 规则做前置校验，失败时 `state.set_feedback(true, err)` + 错误 Toast，并保留用户输入供修改，不写草稿/不显示 `✓`；
- 或在派发后回读 `cx.store.preferences.get_untracked()` 校验是否真正写入，未写入则报错；
- 补充定向单测：非法路径 → 零 `HarnessBinaryOverride` 成功态、有错误反馈、无 `已保存` Toast；合法路径 → 成功。

---

### P1-2　Settings 局部状态跨关窗永久驻留（`thread_local` 永不清理），违反「关窗后只保留权威模型，重开按现值派生」

**证据（带行号）**
- `crates/app-nsh/src/features/settings_shell/state.rs:854-882`：`thread_local! static SETTINGS_STATES: RefCell<HashMap<usize, Rc<SettingsShellState>>>`，`ensure_settings_state` 懒建后永久缓存，`remove_settings_state` 仅在 `tests.rs:56,156` 的 `TestHarness::drop` 调用；生产代码没有任何调用点（全仓 grep 已核实）。
- `crates/app-nsh/src/features/settings_shell/state.rs:609-634`：`SettingsFormDrafts::from_preferences`、`collect_engine_probes`、`project_default_harnesses`、`confirm_modal`、`input_composing`、`toast` 只初始化一次，之后再无在挂载/重开时按权威值重置的逻辑。
- `crates/app-nsh/src/features/settings_shell/mod.rs:40-41`：`install(cx)` 在应用根启动时即创建该状态；关闭/重开设置窗不会重建。
- `crates/app-nsh/src/features/settings_shell/shell.rs:47-59`：`mount_settings_shell` 直接复用 `ensure_settings_state(&store)`，仅处理 Archived 列表加载，不重置/派生任何表单或模态框状态。
- 设置窗关闭路径 `crates/app-nsh/src/shell/mod.rs:476-485`：`on_open_change` 只在 `!open` 时清 `settings_open` / `settings_window_ref` / `settings_coordinator`，完全不触碰 `settings_shell` 的局部状态；`UiIntent::CloseSettings`（`dispatch.rs:2527-2532`）也是如此。
- 规范依据：`.workorders/200/DECISION-MEMO.md` §6.4 表格（Settings 行）：**「关窗后只保留权威模型，重开按现值派生，不读取 token 行 revision」**；同节「双窗和静止」要求 Settings 连续开关 50 次偏好双向一致。

**可达的脏状态反例**
1. **脏表单跨关窗残留**：Settings → Engines 输入未保存的路径/模板字段 → 点窗口右上角 X（原生关闭，不走 Esc/mod+w 拦截器）→ 重开设置窗：旧草稿与 Engines 脏点原样出现；若期间偏好经 Core/其他入口更新（如 `InitialStateLoaded` 重新同步 prefs），页面仍显示过期草稿，不会按现值派生。
2. **确认框跨关窗残留**：打开「确认删除模板 / 确认移除工作区 / 确认彻底删除归档」模态框后点 X → 重开设置窗，模态框仍自动弹出（`state.confirm_modal` 未清）。
3. **`input_composing` 残留可永久吞掉 Esc/mod+w**：`render_text_input`（`shell.rs:942-952`）与模板 textarea（`engines.rs:1310-1316`）共用同一个 `state.input_composing: RefCell<bool>`；若中文组合输入期间卸载输入框/切页/原生关窗，`on_composition_change(false)` 未必到达，标志永久为 `true`。`intercept_close`（`state.rs:808-821`）看到 `input_composing == true` 即返回 `PassThroughIme => true`，而父层 `shell/mod.rs:531-533` 只预先检查 `ui.overlays.is_composing`（此时为 false，不会短路），此后 Esc 和 `mod+w` 均被静默吞掉，且状态跨重开保留，用户只有重新聚焦某输入框并完成一次组合输入才可能恢复。没有任何 mount/切页/关窗路径复位该标志。
4. **引擎探测与 toast 残留**：闭窗后旧 `engine_probes`、旧本地 Toast、旧 `feedback`、`DiscardUnsavedAndClose` 等继续保留；`last_loaded_archived_section`（`state.rs:605,632`、`shell.rs:55`）只写不读，是死状态，说明“按挂载重置/首次加载”逻辑没有真正闭环。

**修复要求（本单白名单内可完成）**
- 将「按 UiStore 生命期保存」与「按 Settings 窗口挂载期派生」分离：至少在 `mount_settings_shell` 进入（或在 `install` 外的挂载回调）时按当前权威偏好重新派生 `drafts`、清空 `confirm_modal` / `feedback` / `input_composing` / 本地 `toast` / `copied_key` / `inline_check`，并刷新 `engine_probes`；
- 或在窗口关闭路径可观察的位置（例如 `mount` 注册的 cleanup/重新挂载检测，或 `settings_open` 的读取边沿）清理/重置；
- `input_composing` 改为按输入实例管理或在失焦/卸载/切页时复位；
- 补充单测：模拟卸载后重新 `mount`/重建 settings 状态，断言草稿按最新 `UiPreferences` 派生、`confirm_modal`/`toast`/`input_composing` 为重置态、`Esc` 不会被陈旧 IME 标志吞掉。

---

## P2 级问题（建议本轮或下一轮一并处理）

### P2-1　Toast 未复用 `cx.store.toast`，而是另建 Settings 局部 `ToastController` 与局部覆盖层

**证据**
- `state.rs:600,627,652-667`：`SettingsShellState` 自持 `toast: RefCell<ToastController>`；`show_toast` 写本地控制器并自建 `timer(TOAST_DEFAULT_DURATION)` 任务。
- `shell.rs:732-749`：渲染独立的 `settings-toast-layer` / `render_toast_overlay(..., "settings", ...)`。
- `mod.rs:74-88`：错误事件写本地 toast + feedback；而 `UiStore` 的全局 toast 在 `store/mod.rs:1165`，只由主窗 `shell/overlays.rs:166-212` 渲染；同时 `bridge/reducer.rs:3236-3240` 对每个 `CoreEvent::Error` 还会往 `EffectRequest::ShowToast` 推一条 store toast，因此同一错误可能在主窗与设置窗出现两条不同步的 Toast。
- 审查任务书（`REVIEW_TASK_R1.md` §3.3）明确要求“清理设置窗 Toast … 复用 `cx.store.toast`”。

**说明/建议**
- 基线参考实现本身也是 SettingsWindow 自持 `toast`（`crates/app/src/settings/mod.rs:315,1461-1479`），且全局 store toast 覆盖层当前只挂在主窗，因此在独立窗口里自持 Toast 在功能上可自洽；但与本轮审查口径字面不符。
- 若按审查口径强制复用 `cx.store.toast`：需要让 Settings 窗口也渲染 store toast（避免与主窗重复出现）并让关闭拦截器清理 `ui.toast`；否则请主监督 S 明确确认“Settings 局部 ToastController 可接受”的口径。不能既不澄清又保留与任务书冲突的实现。

### P2-2　启动静默更新检查无 5 秒延迟、且在 `install` 渲染期触发；headless 分支会把状态永久卡死

**证据**
- `mod.rs:95-102`：在 `install(cx)`（应用根渲染阶段）直接 `trigger_check(..., silent=true)`，无基线中的 5 秒延迟与延迟后重新检查 `auto_check_updates`（基线 `crates/app/src/main.rs:1296-1308`）。
- `updater.rs:180-191`：`set_status` 在 `install` 期间写 `self.rev` / `ui.signals.update_pill_label`。
- `updater.rs:195-207`：`trigger_check` 先把状态置为 `Checking`，`if try_os().is_none() { return; }` 直接返回，**状态永远停在 `Checking`**（之后 `can_check` 对 manual/silent 都返回 false，检查/下载按钮永久不可用）。
- `updater.rs:226-247`：`trigger_download_and_install` 同样在 `try_os().is_none()` 时直接返回，状态永久停在 `Downloading`。
- 另外 `trigger_check` / `trigger_download_and_install` 使用 `std::thread::spawn` 起阻塞线程（一次性可接受，不会阻塞 UI 线程），但 `try_os` 保护应放在置状态之前或失败时回滚为 `Idle`/`Failed`。

### P2-3　`CoreEvent::Error` 观察器的 operation 白名单不完整，部分设置页命令失败不会进入 Settings feedback

**证据**
- `mod.rs:74-85` 仅匹配 8 个操作：`UpsertSlashTemplate`、`DeleteSlashTemplate`、`OpenWorkspace`、`RemoveWorkspaceMigrateToUncategorized`、`SetProjectWorktreePolicy`、`UnarchiveThread`、`PurgeAllArchivedThreads`、`UpdateLongSessionPolicy`。
- 但设置页还会派发：`RefreshModels`（`engines.rs:438-440`）、`SetSharedWorkspaceEnabled`（`workspaces.rs:773-779`）、`SetHarnessDefaults` / `SyncAllHarnessDefaults`（`engines.rs:1478-1495`）、`SetWatchdogConfig`（`apply_preference_patch` 内部差异派发）等；这些失败不会触发 Settings 的 feedback banner/错误 Toast（虽然全局 reducer 会往 store toast 推一条，但设置窗内无反馈，且按 P2-1 该 Toast 只在主窗可见）。

### P2-4　`SlashTemplatesUpdated` 外部同步会覆盖用户正在编辑的未保存字段（注释与行为不符）

**证据**
- `state.rs:776-790`：注释声称“without clobbering active unsaved edits”，但判定条件只有 `tpl_name_input.eq_ignore_ascii_case(&orig_name)`。用户正在编辑同一模板的 `tpl_desc_input` / `tpl_body_input` / `tpl_harness` / `tpl_thinking`（未改名字）时，外部（208）触发 `SlashTemplatesUpdated`，`drafts.load_template_form(found)` 会整体覆盖全部草稿字段，丢失未保存编辑。
- 测试 `tests.rs:727-744` 还把“外部更新刷新表单”固化为预期，但未覆盖“存在本地未保存编辑时不应覆盖”的分支。
- 建议：仅当当前表单各字段等于其基线（无脏编辑）时 `load_template_form(found)`；否则仅更新基线引用/记录待合并冲突，保留用户输入。

### P2-5　`mount_settings_shell` 在 `dynamic` 之外产生挂载副作用；`last_loaded_archived_section` 只写不读

**证据**
- `shell.rs:53-59`：`mount_settings_shell` 在返回 `dynamic` 之前直接 `dispatch(ListArchivedThreads)`（当前 section 为 Archived 时）。若窗口内容闭包因根重绘重新执行，每次都会重复派发该读命令；且没有使用 `last_loaded_archived_section` 做幂等（该字段 `state.rs:605` 仅在 `shell.rs:55` 写入，全仓无读取）。
- 同理，直接以 `OpenSettings(Engines)` 打开设置窗（非点击导航）时，`mount` 不会刷新 `engine_probes`，仅在导航点击（`shell.rs:201-203`）或 WorkspaceOpened/Removed（`mod.rs:69-73`）时刷新。
- 建议把加载/刷新放进挂载生命周期或已订阅信号的受控 `effect`/一次性守卫内，并移除死字段。

### P2-6　「默认工作区 / 设为默认」仅本地草稿状态，不持久化也不影响任何新建会话，Toast 语义误导

**证据**
- `state.rs:419,451,615-618`：`default_workspace_id` 仅存在于 `SettingsFormDrafts`，初始化取 `active_workspace_id`。
- `workspaces.rs:66-71,579-592,664-684`：「设为默认」仅写 `st_def.drafts.borrow_mut().default_workspace_id = Some(..)` 并弹 Toast `已将「X」设为默认工作区`。
- 全仓不存在对应 `UiPreferences` 字段、`UiPreferencePatch` 变体或 `UiCommand`，也没有消费者读取 `default_workspace_id`；设置窗状态重建/应用重启后即丢失，对新建会话没有任何影响。
- `DISPATCH.md` 明确列了「工作区（…/默认工作区/…）」覆盖项。若产品要求是持久化“默认工作区”，本单白名单内无法实现，应上报 S 补共享契约/命令；若只是本页展示态，应改文案/Toast 为“当前标记”并避免宣称已设为默认。无论哪种，现状是“看似生效实际无效”的操作。

### P2-7　单元测试存在覆盖空洞：页面渲染与 215 委派路由未被真实执行

**证据**
- `tests.rs:231-285`：`three_groups_eight_sections_navigation_and_settings_extra_delegation` 中，对 Peers/Usage/Monitor 的验证是**手动直接调用** `harness.cx.ports.settings_extra.render_extra_section(&harness.cx, extra)`（`tests.rs:258-268`），并未驱动 `settings_shell::mount`/`render_page_area`；随后 `mount` 只把 `settings_section` 设为 Appearance 并 `let _root_el = mount(..)`（`tests.rs:278-284`），外层 `dynamic` 闭包在单测中并未求值，连 Appearance 页面渲染函数都未执行。
- 因此 5 个核心页的 `render_page`（含 `engines.rs`、`workspaces.rs`、`archived.rs`、`background.rs`）以及 215 真实委派分支（`shell.rs:294-305`）从未在单测里运行；运行时 panic（如 `unreachable!`、索引或借用冲突）不受测试保护。
- `tests.rs:861-915` 静态字号审计只解析 `.text_size(px(<数字字面量>))` 并黑名单若干 token，未直接断言 `ui_font_px(theme) >= 15.0` / `code_font_px >= 13.0` 的实际返回值；也无法覆盖共享 `render_toast_overlay`（见 P2-8）。
- 建议：在测试中直接调用各页 `render_page`（在 runtime 内构建元素）并至少对 215 委派通过驱动 `mount`/`render_page_area` 或抽取可测路由函数验证；为非法路径错误分支、重开状态重置、字号钳制函数加断言。

### P2-8　共享 `render_toast_overlay` 渲染的字号低于 15px 铁律（父共享组件，需 S 裁决）

**证据**
- `shell.rs:744` 复用 `theme::render_toast_overlay`；该函数在 `crates/app-nsh/src/theme/toast.rs:385,394` 使用 `theme.typo.ui_sm_size`，并在 `:408` 使用 `theme.typo.caption_size` 渲染 Toast 文本与 `Esc` 提示。
- 默认刻度 `crates/core/src/theme.rs:768-772`：`caption_size = 10.0`、`ui_sm_size = 11.5`、`ui_size = 13.0`；均低于 15px。
- 本单白名单无法修改共享 toast 组件；若“15px 最小字号”覆盖设置窗内渲染的全部文本，则需 S 允许升级共享 toast 的排版刻度，或 214 侧自定义设置窗 Toast 渲染（使用 `ui_font_px >= 15`），否则设置窗的 Toast 是 30 域内唯一低于 15px 的可见 UI 文本。

### P2-9　离线 / 无 Core 回放模式下，设置页破坏性/持久化操作仍弹成功 Toast 但无任何效果

**证据**
- `archived.rs:400-415`（恢复）；`shell.rs:684-718`（确认删除模板/移除工作区/彻底删除归档）；`workspaces.rs:445-458, 773-779, 948-953`；`engines.rs:1615-1665` 等均先弹成功 Toast，再靠 `UiIntent::DispatchCore` 落地。
- `bridge/dispatch.rs:2944-3032` 的 `DispatchCore` 默认分支 `let _ = dispatch_core_command(...)` 丢弃 `Err(CommandSendError::Disconnected)`；无 Core 时 `handle_intent` 不会产生错误事件或回退更新模型，用户看到“已移除/已恢复/已删除”提示但界面无变化。
- 基线在多个动作上有离线回退（如 `confirm_remove_workspace` 本地 `snap.workspaces.retain`、`unarchive_thread_in_main_window`、`sync_workspace_worktree_policy_local`、`upsert_local_slash_template` 等）。Stage 2 单写者约束下 214 不能直接改 `model`，但至少应在派发前确认 `store.core.is_some()` / `has_live_command_transport`，无 Core 时改为警告/失败提示，或在 S 侧补 reducer 回退。

### P2-10　跨域消费者尚未在冻结父层落实：默认引擎/审批模式/新会话模型 prefs 与 per-workspace sidecar 当前无消费者

**证据**
- `engines.rs` 的 `DefaultHarness`、`DefaultApprovalMode`、`NewSessionModelPolicy`、`ManualDefaultModel`、`DefaultThinkingLevel` 均只写 `UiPreferences`（`dispatch.rs:3886-3903`）并同步 `SyncAllHarnessDefaults` / `SetHarnessDefaults`；冻结父层的 `UiIntent::NewThread` 处理（`dispatch.rs:2260-2305`）只在显式传入 `harness: Some(..)` 时设置新会话 harness，不读取 `prefs.default_harness` / 默认审批模式 / 默认模型策略；`NewThread` 由 `workspaces.rs:650-660` 调用时传 `harness: None`。
- per-workspace sidecar（`state.rs:214-251`、`workspaces.rs`）写入 `workspace-harness-preferences.txt`，但 app-nsh 除 `settings_shell` 外无任何模块读取 `project_default_harnesses`（全仓 grep 已核实；基线读取方在 `crates/app/src/main.rs`）。
- 这属于 214 白名单外（206/208/205）的接线问题，不构成本单越界，但「设置默认引擎/审批模式/工作区默认引擎」在整机 1:1 上要真正生效，必须在 208/206 或父层补消费者；请 S 在集成时明确责任单并排期验证。

---

## 已核查通过项（对抗性复核证据）

### 1) 白名单与变更集纯净性
- `git diff --name-status 209552c5..65acc71e` 仅 10 个文件，全部位于 `crates/app-nsh/src/features/settings_shell/`：`mod.rs`（替换占位 108 行）、`state.rs`、`shell.rs`、`appearance.rs`、`engines.rs`、`workspaces.rs`、`archived.rs`、`background.rs`、`updater.rs`、`tests.rs`；无父文件、其他域、`Cargo.toml`/`Cargo.lock` 改动。
- `mod.rs:20-28` 仅声明本域子模块；`mount`（`mod.rs:105-108`）仅转发 `shell::mount_settings_shell`；`install` 只注册 `settings_close_interceptors`、`event_observers` 与启动更新检查，无 `UiIntent` handler 越界。

### 2) 3 组 8 页导航与 `SettingsExtraPort` 解耦委派
- `state.rs:118-137` 的 `section_group` 与 `window/mod.rs:229-258` 的 `SettingsGroup::ALL/sections()` 一致：偏好设置（Appearance/Engines/Background）、管理（Workspaces/Archived/Peers）、诊断（Usage/Monitor）。
- `shell.rs:144-261` 按 `SettingsGroup::ALL` 渲染组头与 8 个导航项，test_id 使用 `section.nav_element_id()`；滑动指示条 `settings_nav_indicator_y`（`state.rs:173-196`）与 `SETTINGS_NAV_*` 常量逐项推导自洽（已手工复算全部 8 个 Y 偏移与组间距一致）。
- `shell.rs:294-305`：`SettingsExtraSection::from_section(section)` 为 `Some` 时严格调用 `cx.ports.settings_extra.render_extra_section(cx, extra)`，核心 5 页走本域 `render_page`，Peers/Usage/Monitor 不可达分支为 `unreachable!`，未硬编码 215 页面或越界写入。
- 点击导航派发 `UiIntent::OpenSettings(section)`（`shell.rs:209`），由 `bridge/dispatch.rs:2499-2526` 聚焦/切页现有窗口；切到 Monitor 之外时会清除 `monitor_live_enabled`（`shell.rs:197-199`）；Archived 切页/首次挂载会请求 `ListArchivedThreads`（`shell.rs:53-59,204-208`）。

### 3) 字段级偏好 Patch（零全量覆写）
- 全仓 grep `UpdatePreferences`：仅出现在注释与“禁止出现”的测试断言（`tests.rs:331-336,871-874`），生产文件零命中；无直接 `update_ui_preferences`/`set_*_preference` 旁路调用。
- 逐项映射核验：
  - Appearance：`PromptPredictionEnabled`（`appearance.rs:74-78`）、`SetThemeMode`（`appearance.rs:1043`）、`SessionNavMode`（`appearance.rs:136-139`）、`ProseFontSize`/`ProseFontSizePxX10`（`appearance.rs:215-218,437-439,484-486,533-535`）、`CodeFontSize`/`CodeFontSizePxX10`（`appearance.rs:301-304,456-458,515-517,556-558`）、`Density`（`appearance.rs:337-340`）、`HumorousProcessCopy`（`appearance.rs:365-368`）、`Motion`（`appearance.rs:390-393`）、`AutoCheckUpdates`（`appearance.rs:983`）。字号下限分别由 `PROSE_FONT_SIZE_MIN_PX = 15` / `CODE_FONT_SIZE_MIN_PX = 13`（`theme/preferences.rs:24-27`）与 `parse_font_size_input` 校验，步进/提交/失焦回退逻辑与基线一致。
  - Engines：`DefaultHarness`（`engines.rs:124-127`）、`DefaultApprovalMode`（`engines.rs:169-172`）、`NewSessionModelPolicy`（`engines.rs:333-336`）、`ManualDefaultModel`（`engines.rs:1447-1451`）、`DefaultThinkingLevel`（`engines.rs:1478-1481`）、`HarnessBinaryOverride`（`engines.rs:1521-1526,1554-1557`）。`SyncAllHarnessDefaults` / `SetHarnessDefaults` 仅作 Core 侧镜像同步（`engines.rs:1432-1440,1487-1494`），不覆写整份 `UiPreferences`。
  - Workspaces：`SetHiddenWorkspace`（`workspaces.rs:731-737`）；Worktree 策略走 `UiCommand::SetProjectWorktreePolicy`（`workspaces.rs:445-450`）；移除走 `RemoveWorkspaceMigrateToUncategorized`（`shell.rs:699-703`）；per-workspace 默认 Harness 写独立 sidecar（`state.rs:214-251,745-768`），格式与基线逐字节一致。
  - Background：`WatchdogConfig` 字段级 patch（`background.rs:250-258`），`apply_preference_patch` 内部仅当 watchdog 对象变化才派生 `SetWatchdogConfig`（`dispatch.rs:3959-3969`），无重复派发；长会话策略走 `UiCommand::UpdateLongSessionPolicy`（`background.rs:380,400,418`）；后台模式走 `UiIntent::ToggleBackgroundMode`（`background.rs:215-219`）；退出走 `UiIntent::ExplicitQuit` 且先停 `monitor_live_enabled`（`background.rs:171-176`）。
- `UiStore::model` 零直接可变借用：静态审计（`tests.rs:876-879`）+ 人工复核，所有页面只读 `model.borrow()` 克隆快照；`model.borrow_mut()` 零出现。

### 4) 关闭拦截链与二次确认
- `decide_settings_close_action`（`state.rs:71-100`）优先级：`PassThroughIme > DismissSubOverlay > dirty{Esc: Revert, mod+w: PromptConfirm} > DismissToast > AllowClose`，与任务书要求顺序一致。
- `state.rs:808-851`：子浮层（`confirm_modal` 任一）先取消并返回 true；Esc 脏表单调用 `revert_unsaved_edits` 并按基线弹“已还原未保存的修改” Toast；`mod+w` 脏表单打开 `DiscardUnsavedAndClose` 二次确认（`shell.rs:556-577`），确认后 `execute_confirm_modal`（`shell.rs:721-730`）还原草稿、关本地 Toast、停 monitor live、派发 `CloseSettings`；取消/点击遮罩恢复编辑；允许关闭时返回 false 并清 `monitor_live_enabled`（`state.rs:846-849`）。
- `install` 已在 `mod.rs:43-50` 以名称 `"settings_shell"` 幂等注册到 `cx.ports.settings_close_interceptors`；`shell/mod.rs:529-558` 的 Esc/`mod+w` 键盘路径会在调用拦截器前正确处理 `overlays.is_composing`，并在拦截器返回 true 时停止关窗。
- 纯状态机与真实注册表链路均在 `tests.rs` 覆盖（含 IME、模态框、Esc 逐级还原→清 Toast→放行、`mod+w` 确认→`CloseSettings`）。

### 5) 5 核心页 1:1 业务覆盖度（对照 `crates/app/src/settings/pages/**`）
- **Appearance**（`appearance.rs`）：软件更新区（版本号、状态徽标、检查/下载重试按钮、Release Notes 摘要、SHA256SUMS 校验缺口提示、错误消息、`auto_check_updates` 开关）、Prompt 预测、深/浅主题卡片（mini preview）、`SessionNavMode`、正/代码字号数值输入+步进 0.5+预设+错误提示+实时排版预览（正文/代码/行高/行内代码块）、密度、趣味文案、动效偏好、材质/渲染管线/字体栈 KV 状态均与基线等价；`总结`/`format_font_size_px`/异常输入回退行为与基线一致。
- **Engines**（`engines.rs`）：默认新会话引擎、权限审批 5 档（含危险档红色状态与警告条）、默认模型策略（FollowLast 汇总 / Manual：三引擎 tab、模型列表、同步模型、手动模型输入/应用/清空/最近使用 KV）、三引擎默认思考档位（未指定+全部档位）、引擎发现（重探测、来源标签、解析路径、自定义路径保存/恢复自动、运行时 reclaim 状态）、`/` 模板管理（左列新建/选择、右列 name/desc/harness/model/thinking/正文 textarea、删除二次确认、重命名先删后 upsert、解析 `---` 3 字段头）、`SlashTemplatesUpdated` 双向同步、`SB_APP_VERSION` 更新状态机与顶栏 pill 同步（`format_update_pill_label` + `ui.signals.update_pill_label`，`updater.rs:174-191`）均与基线和 `crates/core/src/updater.rs` 语义对齐。
- **Workspaces**（`workspaces.rs`）：新增路径输入+回车/按钮+本地目录选择框、搜索/排序（默认/名称升降序）/显示隐藏筛选、行内名称+路径+主窗当前/内置/Unity/共享/隐藏徽标、Worktree 3 档（禁用高亮红）、移除（二次确认迁移未分类）、新建会话（`UiIntent::NewThread`）、打开目录/终端（`platform_open`）、侧栏隐藏（`SetHiddenWorkspace`）、共享白名单开关+ID 复制、默认引擎 4 选项（sidecar）、默认工作区展示（问题见 P2-6）。与基线及任务书要求覆盖一致。
- **Archived**（`archived.rs`）：顶部刷新+一键彻底删除（空列表禁用态、红色危险样式）、空态与嵌套层级统计、搜索（标题/工作区/引擎/上级标题，不区分大小写）、层级缩进（最多 4 层）、查看（`UiIntent::SelectThread`，Core model 支持 `viewing_archived_thread`）、恢复（`UnarchiveThread { include_descendants }`，带子会话数量文案）、彻底删除二次确认（`PurgeAllArchivedThreads`）与 `ArchivedThreadsPurged` 清理模态框。与基线 + 任务书搜索要求一致。
- **Background**（`background.rs`）：非 Windows 文案分支、Windows 关闭策略双卡片（DesktopCoupled/BackgroundHost，与 `background_host_mode` 信号实时同步）、当前策略 KV、双窗关闭/托盘语义 KV、看门狗 2.0（超时 6 档、二次确认模型 3 档、主会话自动唤醒，字段级比较选中）、超长会话保养（65/75/80% 含硬水位、换棒 2/3/5 次、事实摘要开关，带 `normalized()`）、彻底退出按钮（先停 monitor live 再 `ExplicitQuit`）。与基线 1:1。
- **Updater**（`updater.rs`）：状态枚举与 `can_check` / `download_issue` / `check_status` / `install_status` / `summarize_release_notes`（120 字符 Unicode 省略号）/ `format_update_pill_label` 与基线及 `crates/app/src/settings/updater.rs` 完全等价；版本唯一来源 `env!("SB_APP_VERSION")`（`updater.rs:22-24`；无硬编码旧版本字符串）。

### 6) 15px 最小字号铁律（域内）
- `shell.rs:32-44`：`ui_font_px = px(theme.typo.ui_size.max(15.0))`、`heading_font_px = px((ui_size + 3.0).max(18.0))`、`code_font_px = px(theme.typo.code_size.max(13.0))`。
- 逐文件 grep 所有 `.text_size(...)`：非测试文件全部使用 `ui_font`/`heading_font`/`code_font_px`/`ui_font_px(theme)`/`px(prose_px)`（≥15）/`px(code_px)`（≥13，来自 `max(15)`/`max(13)` 的 theme 值），无 `caption_size`/`ui_sm_size`/`micro_label`/`meta`/`caption`/`engine_badge` 等低字号 token；`render_kv_row` 的 mono 值、路径、版本号使用 `code_font_px`（≥13），其余标签/说明/按钮/开关/导航一律 ≥15。唯一例外是共享 `render_toast_overlay`（见 P2-8，不在本单白名单内）。

### 7) 单次挂载响应式与零原始 token 订阅
- `shell.rs:61-92`：整个设置窗仅一个 `dynamic`，依赖 `settings_section`、`settings_rev`、`theme_mode`、`background_host_mode`、`preferences`、`state.rev`、`state.updater.rev()` 与 `current_theme()`（ThemeRevision）；未读取 `rows`、`RowKey`、`content_rev`、流式 delta/token 信号（grep 证实），修复了占位 `mount` 仅在顶层读一次信号的缺陷。
- 设置域所有局部变更（草稿/模态框/探测/Toast/inline check/复制态/更新器状态）均 `bump()` 对应信号或 `updater.rev`，再由单 `dynamic` 派生渲染；异步仅用于一次性定时器（Toast 2.6s、inline 1.5s）与更新检查/下载线程，无周期轮询、无常驻 RAF 类逻辑。
- 事件观察器是只读的 `CoreEvent` 观察（`mod.rs:52-93`），不修改 `UiStore::model`，`SlashTemplatesUpdated` / `ArchivedThreadsPurged` / `WorkspaceOpened|Removed` / 8 类 `Error` 路由均在白名单内。

---

## 复审建议（最短路径）

1. **必须**：修复 P1-1（路径校验错误反馈 + 禁止伪成功态 + 单测）。
2. **必须**：修复 P1-2（Settings 局部状态按窗口生命周期派生/重置，清理 `confirm_modal`/草稿/IME 标志/Toast/探测缓存，移除死字段或落实“首次加载”守卫；补重开状态测试）。
3. **强烈建议**：就 P2-1（`cx.store.toast` 口径）、P2-6（默认工作区需求归属）、P2-8（共享 Toast 低字号例外）向 S 取得明确裁决；同时修复 P2-2/P2-3/P2-4/P2-5，并补齐 P2-7 的页面渲染与真实委派路由测试。

完成上述 2 个 P1 后即可进入复审；当前状态不建议签收。
