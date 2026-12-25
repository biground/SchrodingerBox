REVIEW 214 f9fb7479b40a3a5aa52350ee54a6721a44b9ed9e approve_with_notes

# WO-214 — R-214 Round 2 增量复审报告

- **工单**：`214` — Wave 2C 独立设置窗口主壳与 5 核心设置页（`features/settings_shell/**`）
- **Worktree**：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__214-feature-settings-shell`
- **分支**：`wo/214-feature-settings-shell`
- **冻结基线 SHA**：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- **被审前序 SHA**：`65acc71eda9fb1884081f3d430000424b7731b71`（R1 `request_changes`）
- **被审新 HEAD SHA**：`f9fb7479b40a3a5aa52350ee54a6721a44b9ed9e`（`fix(app-nsh): resolve R-214 P1/P2 review findings in settings_shell (WO-214)`）
- **增量补丁**：`D:\WorkSpace\Everything\gpui-harness-workbench\.workorders\214\REVIEW_DIFF_R2_INCR.patch`（7 文件，+715/-109）
- **审查方式**：只读核查增量补丁与当前 10 文件源码/测试、冻结父层契约（`window/mod.rs`、`bridge/dispatch.rs`、`theme/preferences.rs`、`shell/mod.rs`、第三方 `element/desktop.rs`/`flow.rs` 挂载语义）。**未修改任何业务源码，未运行 `cargo` / `rustc`**；`git status --short` 为空；`git diff --stat 65acc71..f9fb747` 与 S 提供统计一致；编译/测试结果采信 S 串行核验（`rustfmt --check` 10 文件 exit 0；`cargo check` 0 warnings；连续 3 次 `cargo test` 114 passed / 0 failed）。

---

## 裁决说明

**Verdict: `approve_with_notes`（P0: 0；P1: 0；P2 修复确认 8 项 + 按 S 口径闭环 3 项；剩余非阻断备注 3 项）**

R1 的 2 个 P1 均已真实修复并有针对性回归测试；P2-2 / P2-3 / P2-4 / P2-5 / P2-7 已修复且测试覆盖到位；P2-1 / P2-6 / P2-10 按 S 明确口径闭环或期外豁免。无新增 P0/P1 级问题。剩余均为非阻断备注（P2-9 离线/回放乐观提示、P1-1 极小视觉残留、打开时重复 reset 的轻微开销）。

---

## 一、P1 闭环核验

### P1-1　非法自定义 Harness 路径伪成功 —— **已修复（CLOSED）**

**当前证据（带行号）**
- `engines.rs:1513-1565`：`save_harness_binary_path` 改为返回 `Result<Option<String>, String>`；对输入执行 `trim().trim_matches('"').trim()` 后，在派发前用与偏好层相同的 `workbench_core::process::discovery::executable_file`（`engines.rs:1528-1535`）校验。
  - 非法路径：`state.set_feedback(true, err)` + `show_toast(ToastTone::Error, err)` + `return Err(err)`（`engines.rs:1531-1534`），**不派发** `HarnessBinaryOverride`、不覆盖用户草稿、不触发 `mark_inline_check`、不显示成功 Toast。
  - 合法路径/空值：派发字段级 `UpdatePreferencePatch(HarnessBinaryOverride { harness, path })`（`engines.rs:1537-1542`），更新草稿、用局部 `updated_prefs` 刷新探测器、成功反馈；返回值 `Ok(cleaned)`（`engines.rs:1564`）。
  - UI 两个调用点（`engines.rs:923,948`）显式 `let _ =` 忽略返回值，无未使用 Result 告警（S 确认 0 warnings）。
- `reset_harness_binary_path`（`engines.rs:1567-1593`）同步改为用局部 `updated_prefs.set_custom_binary_path(harness, None)` 刷新探测，行为一致。
- 校验规则与偏好层 `theme/preferences.rs:2437-2464` 完全同源，且清理逻辑（去空白与包裹双引号）与 `set_harness_binary_override` 一致；路径合法后 dispatch 在正常路径同步应用，不再存在“校验 Err 被父层 `let _ =` 吞掉且 UI 伪成功”的链路。

**回归测试证据**
- `tests.rs:427-513` `save_harness_binary_path_rejects_invalid_and_accepts_valid_or_empty`：
  - 不存在路径 → `Err` 含“不存在或不是可执行文件”、零 intent、草稿保留、无 inline check、feedback 为错误、Toast 为 `Error`；
  - 真实临时可执行文件（含包裹引号与空白）→ `Ok(Some(clean_path))`、恰好一条 `HarnessBinaryOverride` patch、草稿规范化为 clean path、inline check 激活、feedback 清空、Toast 为 `Success`；
  - 空白串 → `Ok(None)` 且派发 `path: None`。
- `tests.rs:335-424` 既有 patch 测试已改用真实临时可执行文件（`create_temp_executable_file`，`tests.rs:233-256`，Unix 上自动 `chmod 0755`），断言合法路径 patch 与 `reset` 的 `path: None` patch 均存在且绝无 `UpdatePreferences`。

**微小残留（非阻断备注，见下 R2-N2）**：错误分支未显式清除此前成功保存遗留的 `inline_check` 键（1.5s 内可能短暂同时显示旧 `✓ 已保存` 与错误横幅）；不影响校验正确性。

---

### P1-2　Settings 局部状态跨关窗永久驻留 / 重开不按现值派生 —— **已修复（CLOSED）**

**当前证据（带行号）**
- `state.rs:667-688` 新增 `reset_for_window_open(&self, ui)`：
  - 从当前权威 `ui.preferences.get_untracked()` 重新派生整份 `SettingsFormDrafts`（含字号输入、三引擎路径、默认模型/思考输入、清空模板表单、工作区搜索/排序/显示、归档搜索）；
  - 按当前主窗 `active_workspace_id` 重建 `marked_workspace_id`（原 `default_workspace_id`）；
  - 清空 `confirm_modal`、`feedback`、本地 `toast.dismiss()`、`inline_check`、`copied_key`、`input_composing`、`archived_loaded_for_mount`；
  - 重新 `collect_engine_probes(&prefs)`，并从 sidecar 重载 `project_default_harnesses`（`state.rs:683-686`）；最后 `bump()`。
- `state.rs:691-699` 新增 `reset_ephemeral_on_close`：关窗/卸载时清空模态框、反馈横幅、本地 Toast、inline check、复制态、IME 标志与归档挂载标记（不再保留任何瞬态浮层）。
- 三段生命周期接线，覆盖原生 X 关闭、`CloseSettings`、主窗隐藏/退出以及重新挂载：
  1. `mod.rs:112-128`：`install` 中注册 `effect` 监听 `signals.settings_open` 边沿；`false -> true` 调 `reset_for_window_open`，`true -> false` 调 `reset_ephemeral_on_close`（不在 `install` 同步写信号）。
  2. `shell.rs:54-63`：`mount_settings_shell` 挂载即 `reset_for_window_open(&store)`，并注册 `cleanup` 在窗口内容卸载时 `reset_ephemeral_on_close`（与 NSH `Window` 的 `Region::If` branch owner 生命周期匹配，见 `third_party/nsh/nsh-core/src/element/desktop.rs:738-742,831` 及 `flow.rs:135-158` 的 `untracked(owner.scope(...))` 语义：窗口内容仅随 `open` 翻转重建，不会因页面内信号变化而重复调用 `mount` 清空正在编辑的草稿）。
  3. 父层 `shell/mod.rs:477-485` 原生关闭始终回写 `signals.settings_open=false`，因此会触发上述 `true -> false` 边沿 + 窗口 branch cleanup 双重清理，无漏网关闭路径。
- IME 残留加固：
  - `shell.rs:1115-1117`（`render_text_input`）与 `engines.rs:1307-1309`（模板正文 textarea）增加 `.on_blur(|| input_composing = false)`；
  - 导航点击时主动 `*state_nav.input_composing.borrow_mut() = false`（`shell.rs:214`）；再加上 `reset_for_window_open` / `reset_ephemeral_on_close` 均复位该标志，不再存在陈旧 `input_composing=true` 导致 Esc/`mod+w` 永久被 `PassThroughIme` 吞掉的路径。
- 死状态消除：`last_loaded_archived_section` 已替换为 `archived_loaded_for_mount` + `claim_initial_archived_load`（`state.rs:650,654-662`），在 `shell.rs:65-76` 的 `effect` 中使用，并在 open/close reset 中复位（`state.rs:681,698`），不再只写不读。

**回归测试证据**
- `tests.rs:515-610` `reopen_settings_resets_dirty_drafts_ephemeral_modals_toast_and_composing`：
  - 污染草稿（`"99"` / 未保存路径）、打开确认模态框、错误反馈、错误 Toast、置 `input_composing=true`，先验证 Esc 被阻塞；
  - 修改权威 `UiPreferences`（prose `17.5`、`default_harness=Agy`）后经 `mount` 重开：断言草稿按新偏好派生（`"17.5"` / Agy）、路径草稿清空、模态框/反馈/Toast/IME 全清、Esc 重新放行；
  - 断言 Archived 首次挂载仅派发一次 `ListArchivedThreads`，同 mount 周期重复 claim 返回 false；
  - 直接 `mount_owner.dispose()` 触发 `cleanup`，断言模态框/Toast/IME 被清；
  - 驱动 `settings_open` `false -> true` / `true -> false` 边沿，断言 draft 重新派生、模态框与 IME 清理。
- 既有 `settings_close_interceptors_block_sub_overlays_dirty_forms_toast_then_allow_close`（`tests.rs:612-724`）继续覆盖关闭拦截优先级链。

---

## 二、R1 P2 项闭环核验

| R1 项 | 状态 | 复核证据（行号） |
|---|---|---|
| **P2-1** Toast 复用/口径 | **按 S 裁决闭环** | 独立设置窗保留局部 `ToastController`（S 批准）。`shell.rs:761-845` 改为自绘 `settings-toast-pill`：图标、消息、`Esc` 提示全部使用 `ui_font_px(theme)`（>=15px，`shell.rs:764,822,831,837`）；关闭/卸载/重开/边沿均清空本地 toast（`state.rs:677,694`、`shell.rs:59-63`、`mod.rs:124-125`）。静态审计新增禁用 `render_toast_overlay(`（`tests.rs:1255`），全生产文件零命中。 |
| **P2-2** 启动检查延迟/headless 卡死 | **已修复** | `mod.rs:35,130-150` 新增 `STARTUP_UPDATE_CHECK_DELAY = 5s`，延迟后重新检查 `shutdown_closing` 与 `auto_check_updates`（与基线 `crates/app/src/main.rs:1296-1307` 对齐），并用 `Weak` 防止状态/Store 销毁后悬垂；`updater.rs:204-207,239-247` 将 `try_os().is_none()` 判断移到 `set_status(Checking/Downloading)` 之前，headless 不再卡死状态。`tests.rs:783-790,796-802` 断言延迟常量与 headless 触发后状态保持 `Idle` / `Available` 不变。 |
| **P2-3** Error 操作白名单 | **已修复** | `mod.rs:38-57` 抽出 `is_settings_error_operation`，补齐 `SetSharedWorkspaceEnabled`、`ListArchivedThreads`、`RefreshModels`、`SetHarnessDefaults`、`SyncAllHarnessDefaults`、`SetWatchdogConfig`、`SetBackgroundHostMode` 共 15 项，覆盖本域全部派发命令；`mod.rs:101-105` 使用该函数。`tests.rs:1060-1118` 校验白名单、真实 observer 对 `RefreshModels` 错误写入 feedback+Error Toast、无关 `SendMessage` 不污染设置窗。 |
| **P2-4** 模板同步覆盖脏编辑 | **已修复** | `state.rs:408,487` 引入 `tpl_baseline`；`state.rs:507-514` 基线优先取 `tpl_baseline`；`state.rs:540-551` 新增 `has_slash_template_unsaved_edits`；`state.rs:845-867` 外部更新时：干净→重载新版本；脏→仅更新 `tpl_baseline` 保留用户输入；外部删除：干净→清空，脏→保留输入并解除 `tpl_editing_original_name` 供另存新模板。`tests.rs:979-1058` 覆盖四分支，且 `revert_unsaved_edits` 会回到最新远端基线。 |
| **P2-5** 挂载副作用/死字段 | **已修复** | `shell.rs:65-76` 将初始 `ListArchivedThreads` 迁入 `effect` 并受 `claim_initial_archived_load` 幂等守卫；导航点击仍按需刷新（`shell.rs:222-226`），且同步置 `archived_loaded_for_mount=true` 防 effect 重复派发；原只写字段已重命名并在 `claim_initial_archived_load` 读取。`tests.rs:575-584` 验证 mount 只派发一次、重复 claim 被忽略。 |
| **P2-6** 默认工作区误导 | **按 S 裁决闭环** | `state.rs:420,453,635,672` 与 `workspaces.rs:67,588,669-684` 改名为 `marked_workspace_id`；徽标文案改为「当前标记」（且仅 `is_marked && !is_main_active` 显示），按钮改为「标记关注」，Toast 改为 `Info` 且文案「已在当前设置窗标记…（仅本次展示，不影响全局默认持久化）」。与冻结契约无持久化字段的前提取舍一致，不再宣称全局默认。 |
| **P2-7** 测试覆盖空洞 | **已修复** | `tests.rs:282-305` 针对暗/亮 × 全部密度直接断言 `ui_font_px>=15`、`heading_font_px>=18`、`code_font_px>=13`；`shell.rs:298-321` 抽出 `render_section_body`，`tests.rs:307-323` 对全部 8 个 section 真实路由，5 核心页渲染不 panic、Peers/Usage/Monitor 经 spy 断言恰好各一次；`tests.rs:325-331` 在 `create_root` 内真实 `mount` 后 dispose；另新增 P1-1 / P1-2 / P2-3 / P2-4 / P2-2 专项测试（`tests.rs:427-610,727-847,938-1118`）。 |
| **P2-8** 共享 Toast 低字号 | **已修复** | 设置窗不再复用 `theme::render_toast_overlay`（其 `ui_sm_size`/`caption_size` 低于 15px），改为本地 `ui_font_px >= 15` 的 Toast 渲染（`shell.rs:761-845`），静态审计加入 `render_toast_overlay(` 禁用项（`tests.rs:1255`）。 |
| **P2-10** 跨域消费者接线 | **期外豁免** | S 明确由后续集成单负责；本单仅保证字段级 patch / sidecar 写入与 `SyncAllHarnessDefaults` / `SetHarnessDefaults` 派发正确（未改动，维持 R1 核验结论）。 |

---

## 三、R1 遗留与新增非阻断备注（P2，供后续集成/打磨参考）

### R2-N1　离线 / 无 Core 回放下设置动作仍弹成功 Toast（P2-9 未变）
- 证据：`archived.rs:400-415`、`shell.rs:686-757`（`execute_confirm_modal` 三处成功 Toast）、`workspaces.rs:445-458,773-779,948-953`、`engines.rs:1615-1665` 仍先提示成功再依赖 `UiIntent::DispatchCore`；父层 `bridge/dispatch.rs:2944-3032` 默认分支对 `dispatch_core_command` 的 `Err(Disconnected)` 静默忽略。
- 影响：真实桌面有 Core 时正常；仅影响 `--scenario` 等无 Core 回放/离线演示中用户点击后的反馈真实性。非本单红线，建议后续由 S 决定是否在 reducer 补离线回退或在 214 侧依据 `store.core.is_some()` 改弹警告。

### R2-N2　非法路径校验错误分支未清除上一轮 inline check（极轻微视觉残留）
- 证据：`engines.rs:1528-1535` 错误分支仅 `set_feedback` + Error Toast；未清除 `inline_check` 中 `settings-save-path-{code}` 键。若用户 1.5s 内刚成功保存合法路径，随后立即改成非法路径再点保存，按钮可能在错误横幅同时短暂保留 `✓ 已保存` 高亮直至定时器到期。
- 建议（可选）：错误分支调用 `state.inline_check.borrow_mut().clear_if_seq(...)` 或直接重置 `InlineCheckState::default()`（并 `bump` 已由 set_feedback 触发）。

### R2-N3　打开设置窗时两次 `reset_for_window_open` 的轻微重复开销
- 证据：`mod.rs:119-127` 的 `settings_open` `false->true` effect 与 `shell.rs:55` 的 `mount_settings_shell` 都会调用 `reset_for_window_open`（各自 `collect_engine_probes` 扫描 + `bump`）。因两者都以权威偏好与状态为输入，幂等且无功能副作用；`render_section_body`/`mount` 测试亦验证状态一致。
- 备注：仅属轻微重复文件探测/重绘开销；若后续追求极致可只保留 mount 侧或 effect 侧，但当前不构成正确性风险。

### R2-N4　文档措辞微差（无功能影响）
- `mod.rs:65-66` 注释仍写「when `auto_check_updates` is enabled」，实际实现改为无条件排 5s 定时器并在到期时再检查 `auto_check_updates`（与基线一致且更合理）。无需改动，登记备查。

---

## 四、白名单与静态复核

- `git diff --name-status 209552c5..f9fb747`：严格 10 个文件且全部位于 `crates/app-nsh/src/features/settings_shell/**`；42 份冻结父文件、`features/mod.rs`、`features/settings_extra/**`、`shell/**`、`store/**`、`bridge/**`、`contracts/**`、`Cargo.toml`、`Cargo.lock` 零改动（与 S 统计一致）。
- `git diff --stat 65acc71..f9fb747`：7 文件 +715/-109，与 `REVIEW_DIFF_R2_INCR.patch` 一致。
- 工作树 `git status --short` 空，HEAD = `f9fb7479b40a3a5aa52350ee54a6721a44b9ed9e`。
- 域内生产文件仍保持：零 `UiIntent::UpdatePreferences`、零直接 `model.borrow_mut()`、零低字号 token、零 `render_toast_overlay(`；全部页面文本仍使用 `ui_font_px/heading_font_px/code_font_px` 或按用户字号偏好钳制的 `prose_px/code_px`。
- 本轮回审未运行任何 `cargo` / `rustc`，仅采信 S 记录的 3/3 并发测试 114 passed、0 warnings、rustfmt 全通过事实。

---

## 结论

R1 指出的 P1-1、P1-2 及高价值 P2（P2-2/P2-3/P2-4/P2-5/P2-7/P2-8）均已真实闭环，P2-1/P2-6/P2-10 已按 S 口径合规处理；未发现新增 P0/P1。**`approve_with_notes`**，可进入后续集成与联调验证。
