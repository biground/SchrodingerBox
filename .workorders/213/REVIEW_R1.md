# WO-213 Round 1 独立对抗性代码审查报告

**Verdict: `request_changes`**

- 工单：`213` — Wave 2B `Ctrl+K` 五域命令面板与本地会话导入（`features/commands/**`）
- 审查人：R-213（Round 1）
- 被审 Worktree：`D:\WorkSpace\Everything\gpui-harness-workbench.worktrees\wo__213-feature-commands`
- 分支 / HEAD：`wo/213-feature-commands` @ `12c03b51c5804dee1ee19c066d6b063ebc8a67b2`
- 冻结基线：`209552c55e367bcc871d5cdb8b0133e024a56af9`
- 审查范围：`.workorders/213/REVIEW_DIFF_R1.patch`（5,259 行）及 worktree 中 `crates/app-nsh/src/features/commands/{mod,palette,import_modal,tests}.rs`；对照基线 `crates/app/src/layout/{palette,import_sessions,events,compose,view,navigation}.rs`、`crates/app-nsh/src/{contracts,store,bridge,shell}/**`、`crates/core/src/{command,model,store}/**` 与 `third_party/nsh/{nsh-core,nsh-base,nsh-platform-*}` 只读核查。
- 合规声明：本次审查**只读**；未修改任何业务源码；**未运行 `cargo` / `rustc`**；仅使用 `git` / `rg` / `sed` 等只读命令。`git diff --name-status 209552c5..12c03b51` 已复核仅包含 `features/commands/**` 下 4 个文件，42 份冻结父文件零改动，白名单与红线范围无越界。
- 说明：主监督 S 已报告的 `rustfmt --check=0`、`cargo check=0`、3 次 `cargo test (109 passed; 0 failed)` 仅作为事实引用，本报告不重复执行。

---

## 0. 结论摘要

- **P0：无**。未发现冻结父文件/白名单越界、重复注册根 `Ctrl+K`/`Esc` 快捷键、自建全局 Toast、<15px UI 字号或按 token 行信号订阅。
- **P1：3 项（阻断通过）**
  1. **P1-1 原生输入框聚焦时键盘导航/关闭实际失效**：`Up/Down` 在 Windows/Linux 完全无响应（仅 macOS 有 `KeyPress("ArrowUp"/"ArrowDown")`），`Esc` 首次只让输入框失焦、弹层不关闭（三平台均如此）；卡片 `on_key_down` 兜底在焦点脱出输入框后根本收不到事件。直接违背审查重点“键盘上下/Enter/Esc 交互”（`palette.rs:1728-1740/1919-1967/2005/2019-2053`、`import_modal.rs:986-1017`）。
  2. **P1-2 `SearchThreads` 错误事件跨消费域/跨请求“串台”并卡死 Palette**：`CoreEvent::Error { operation: "SearchThreads" }` 不带 consumer/query，观察器却只要 Palette 打开且 `awaiting_request.is_some()` 就无条件清空 awaited 并写错误；侧栏搜索或旧查询报错会把新查询的 awaited 清掉，随后合法的 `SearchResults` 因 `awaiting_request=None` 被 `apply_search_page` 丢弃，面板永久显示错误并丢失结果（`mod.rs:359-366`、`palette.rs:891-902`、`reducer.rs:3124-3157`）。直接违背审查重点“`SearchConsumer::Palette` 严格隔离、与侧栏搜索互不串台”。
  3. **P1-3 导入成功后未按 1:1 基线自动关闭弹层并打开首个导入会话，`import_origin_thread_id` 沦为死字段**：提交时写入 origin（`import_modal.rs:339-347`），基线 `events.rs:2178-2243` 在 `failed_count==0 && imported_count>0 && user_stayed_on_origin` 时关闭弹层并打开首个导入 thread；NSH 观察器 `mod.rs:327-344` 从未读取/`take()` 该字段，注释声称的“防止迟到的导入结果劫持用户已切换会话”并无任何消费逻辑。
- **P2：8 项**（详见 §2）：选中行无自动滚动跟随（基线有 `scroll_to_item`）、导入中按 Esc 绕过 active-import 锁并重置 `importing`、背压/断连/离线时 `scanning`/`importing` 可能永久卡死、6 个内置动作与注册命令/文件预览的 `Custom` action 在冻结基线无任何消费方（集成空转风险）、`open_import_modal`/`open_palette_scope` 绕过 `ClosePalette` 失效清理、`skipped_samples`/工作区路径提示词缺失、Toast 文案/色调与基线差异、静态字号检查与死状态字段健壮性问题。
- 其余主体实现质量良好：`SearchConsumer::Palette` 的正向请求派发/代际过滤、五域 `rows()` 单投影、23 条内置命令元数据 1:1、`> ` 命令模式本地拦截、导入筛选/全选/多选/去重/平台路径归一化、兄弟节点 scrim+卡片结构、15px/13px 字号地板、`state_for_store` 跨 remount 状态与 6 组单测覆盖均经逐行核对，只需修复 3 项 P1 并补齐对应回归测试即可复审通过。

---

## 1. P1 级发现（阻断项）

### P1-1 原生输入框聚焦时 `Up/Down` 选择导航在 Windows/Linux 失效，且 `Esc` 首次只让输入框失焦而不关闭弹层

**位置：**
- 命令面板输入框：`crates/app-nsh/src/features/commands/palette.rs:1993-2053`
  - `.auto_focus(true)`：`palette.rs:2005`
  - 仅 `on_submit` 处理 Enter：`palette.rs:2016-2018`
  - `on_key_press` 只处理 `MovePrev/MoveNext/CycleScopeNext`，`Dismiss`/`AcceptSelected` 落入 `_ => {}`：`palette.rs:2019-2053`（`_ => {}` 在 `2051`）
- 卡片兜底 `on_key_down`（`Dismiss | PassThrough => {}`）：`palette.rs:1919-1967`（`1965`）
- 唯一 `capture_keys` 只捕获 Tab/Shift+Tab：`palette.rs:1728-1740`
- 导入弹窗搜索框同样 `.auto_focus(true)` 且**没有任何** `on_key_press`/`on_key_down`：`import_modal.rs:986-1017`（auto_focus 在 `999`）
- 父壳快捷键：`crates/app-nsh/src/shell/mod.rs:565-568`（`KeyOptions { scope: Window, ..Default::default() }` → `When::Auto`）、`shell/mod.rs:809-831`（`on_key_with("escape", opts, ...)`）

**NSH 平台证据（逐行）：**
- `KeyBinding::new`：`When::Auto` 时 `in_text = !keystroke.edits_text()`；`edits_text()` 对所有非 `Char`/非功能键（含 `Escape`/`Enter`/`Up`/`Down`/`Tab`）恒为 `true`（`third_party/nsh/nsh-core/src/keymap.rs:486-497, 813-818`）；`find_with` 在 `editing && !binding.in_text` 时跳过该绑定（`keymap.rs:1135-1142`）。因此父壳 `on_key_with("escape", opts)` 在原生输入框聚焦时**不会触发**。
- 单行原生输入框 `KeyPress` 上报范围：Windows 只发字符/`Backspace`/`Enter`/`Escape`（`nsh-platform-windows/src/text_input.rs:3917, 4314, 4883, 4903, 4918`），**单行 `VK_UP/VK_DOWN` 直接落到 `_ => false`**（`text_input.rs:4856-4930`，单行箭头分支仅 `multiline` 在 `4860-4865`）；Linux 同样只发字符/`Backspace`/`Enter`/`Escape`（`nsh-platform-linux/src/text_input.rs:355, 367, 722, 1179, 1203`）；仅 macOS 额外上报 `ArrowUp/ArrowDown`（`nsh-platform-macos/src/text_input.rs:1270-1280`）。
- 聚焦原生输入框时，除 `Tab`/F 键外的 KeyDown 不会冒泡到祖先：`input_passes_key` 只放行 `Key::F` 与单行 `Tab`（`nsh-core/src/keyboard.rs:208-227`）；Windows `event_target`/`passing_field` 对箭头/Enter/Esc 返回 `None`（`nsh-platform-windows/src/keyboard.rs:433-467`），`press()` 不派发任何祖先 `on_key_down`。
- `Esc` 首次按键行为：Windows `text_input.rs:4910-4920` 发 `KeyPress("Escape")` 后返回 `false`，随后 `navigation::key_pressed` 对聚焦输入框执行 `blur(&field)` 并吞掉该键（`nsh-platform-windows/src/navigation.rs:1654-1668`）；macOS `text_input.rs:1233-1250` + `navigation.rs:1676-1705` 只是把 first responder 还给 root 并吞掉；Linux 同理只离开输入框（`text_input.rs:1182-1204`）。
- nsh-base 自身 `Command` 组件明确注明并规避了该机制：**“An unbound Escape would not reach a dialog around it: in a focused text field the platforms only leave the field”**，并用 `When::Always` + `for_focus` 绑定 `up/down/enter/escape`（`third_party/nsh/nsh-base/src/command.rs:936-1020`）。

**对抗性场景与影响：**
1. 打开 `Ctrl+K`（输入框 `auto_focus` 立即聚焦）→ 按 `↓/↑`：Windows/Linux 下既不会产生 `KeyPress("ArrowUp/Down")`，也不会把 `KeyDown` 冒泡给卡片 `on_key_down`，选中行完全不动；默认“全部”域通常有 20 条会话 + 提问 + 文件 + 工作区 + 23 命令（>40 行，`palette.rs:965-1086`），键盘不可用。
2. 打开命令面板或导入弹窗后按 `Esc`：输入框聚焦 → 父壳 Escape 绑定因 `in_text=false` 不触发 → 平台只让输入框失焦并吞键；弹层保持打开，与底部提示“Esc 返回”不符，需再按一次 `Esc`（此时 `editing=false`，父壳绑定才生效）。Windows 上失焦后的 `Enter/Up/Down` 也一并失效（`key_target` 退化为 root，事件不经过卡片）。
3. 卡片 `on_key_down` 兜底在焦点离开输入框后也收不到键（`key_start` 从 root/window 起点向上冒泡，卡片不是其祖先）；点“加载更多”等不关闭弹层的行不会重新 `focus` 输入框，键盘随即失效。
4. 6 组单测只覆盖纯函数 `decide_palette_key_action`（`tests.rs:499-524`）与 state 方法，未覆盖 NSH 原生输入框真实按键路由，故 109 个测试未捕获。

**修复建议（在 `features/commands/**` 白名单内可完成）：**
- 参照 `nsh-base/src/command.rs:936-1020`：在输入框聚焦期间用 `on_key_with("up"/"down", KeyOptions { when: When::Always, repeat: true, .. })`（以及必要时的 `enter/escape`）做**生命周期随弹层开关清理**的局域绑定；`Esc` 也可直接在输入 `.on_key_press` 收到 `"Escape"` 时（Windows/mac/Linux 三端均会发 `KeyPress("Escape")`）派发 `UiIntent::DismissOverlay(OverlayDismissTarget::CommandPalette / ImportSessionsModal)`，从而复用父壳 Esc 目标而**不重复注册根快捷键**。
- 注意现有静态守卫 `tests.rs:843-848` 把 `on_key_with("escape"` 一律视为违规；修复时应把守卫收窄为“禁止全局/根级重复绑定 Ctrl+K/Esc”，允许弹层存活期内的局域 `When::Always` 绑定，并新增真实按键路由的回归测试（可注入 KeyEvent/驱动 Core 模拟输入框、Up/Down/Esc 流程）。
- 非关闭型行（`LoadMoreThreads`）点击后应恢复输入框焦点（`input_ref.focus()`），避免键盘链路中断。

---

### P1-2 `SearchThreads` 错误无 consumer/query 标识，Palette 错误恢复无条件清空 awaited，导致侧栏搜索/旧查询错误串台并永久吞掉有效 Palette 结果

**位置：**
- 观察器错误分支：`crates/app-nsh/src/features/commands/mod.rs:345-368`，关键在 `359-366`：
  ```rust
  } else if op.starts_with("SearchThreads") && ui.overlays.borrow().palette_open {
      let mut pal = state.palette.borrow_mut();
      if pal.awaiting_request.is_some() {
          pal.awaiting_request = None;
          pal.search_error = Some(message.clone());
          drop(pal);
          state.bump_ui();
      }
  }
  ```
- 结果应用强依赖 `awaiting_request` 存在且 `(query,page)` 精确匹配：`palette.rs:891-902`
- 派发/代际：`palette.rs:874-884, 1152-1225`；Palette 请求可能因单飞槽排在 Sidebar 请求之后（`reducer.rs:3124-3157` 释放失败槽并推进 `next_search`，`store/mod.rs:133-205` 单飞协调器）。

**问题证据：**
- `CoreEvent::Error` 只携带 `operation`/`message`，`SearchThreads` 的错误串不含 consumer 或 query（`crates/core/src/command/dispatch.rs:1751, 400`；`crates/core/src/command/protocol.rs:972-973`；`reducer.rs:2972-3160`）。
- 观察器无法区分错误来自 `SearchConsumer::Sidebar` 还是 `SearchConsumer::Palette`，也无法区分是旧查询还是当前 awaited 查询；只要 Palette 打开且正在等待任意 Palette 请求，就直接 `awaiting_request = None`。
- 随后的合法回复到达时，reducer 写入 `transient.palette_search_results`（`reducer.rs:590-595`），观察器/同步路径调用 `apply_search_page`，在 `palette.rs:895-896` 因 `awaiting_request` 已为 `None` 直接 `return false`，有效结果被永久丢弃。

**对抗性场景：**
1. 用户在侧栏输入搜索 A（in-flight，单飞占用）→ 打开 `Ctrl+K` 并输入查询 P（Palette 请求入 `queued_palette`，`pal.awaiting_request = Some(P)`）→ 侧栏 A 返回 `CoreEvent::Error { operation: "SearchThreads" }` → reducer 释放 A 并把 queued 的 P 提升派发（`reducer.rs:3124-3157`）→ 观察器却把 P 的 awaited 清掉并显示侧栏错误 → P 的成功 `SearchResults` 到达后被 `apply_search_page` 拒绝，面板无结果且报“搜索失败：…（侧栏错误）”。
2. 纯 Palette 场景也复现：查询 `"a"` 已 dispatched 后用户改打 `"ab"`（`mark_awaiting("ab",0)`，debounce 90ms 内）→ 旧 `"a"` 请求报错，观察器清掉 `"ab"` 的 awaited → `"ab"` 的新请求随后成功返回却被丢弃，直到用户再次改词。

**修复建议：**
- 错误作用域必须 fail-closed 且带上身份：若无法从事件判定来源，则仅在搜索协调器中没有 Palette 活动请求（`in_flight`/`pending_dispatch` 的 consumer 不是 Palette，且 `queued_palette` 为空）时才允许清理 Palette awaited；若当前活动/待发请求正是 Palette（说明该错误来自刚失败的前序 Sidebar 请求或已被泵出的新 Palette 请求），不得清空。
- 更理想：在 `palette.awaiting_request` 上记录最后派发的 query/page/generation，并让 reducer 在 `CoreEvent::Error` 上补齐失败请求的 consumer/query；若受冻结父文件限制无法改 reducer，则在观察器中检查 `ui.search_coordinator` 的活动请求并在无法精确归因时保守保留 awaited，让 90ms/后续重试或用户改词恢复。
- 必补单测：
  1. Sidebar 搜索在飞时打开 Palette 并排队 Palette 查询，注入 `CoreEvent::Error("SearchThreads")` 后紧接成功 `SearchResults(Palette)`，断言 Palette 应用结果且未显示 Sidebar 错误；
  2. Palette 旧查询报错、新查询 awaiting 中（debounce 未发），断言新查询结果仍能落地；
  3. Palette 自身错误（协调器无 Palette 活动请求）仍能正确清锁并显示错误。

---

### P1-3 导入成功后的 1:1 行为断链：未自动关闭导入弹窗/打开首个导入会话，`import_origin_thread_id` 只写不读

**位置：**
- 状态字段与文档承诺：`crates/app-nsh/src/features/commands/import_modal.rs:48-52`（“Active thread snapshot captured when submitting an import batch so late responses never hijack a thread the user manually switched to in the meantime.”）
- 提交时写入：`import_modal.rs:339-347`；打开时清空：`import_modal.rs:129`
- `LocalSessionsImported` 观察器：`crates/app-nsh/src/features/commands/mod.rs:327-344`（只调用 `apply_import_outcome`、算 tone、toast、`bump_ui`，**没有任何**读取 `import_origin_thread_id`、关闭弹层、派发 `SelectThread` 的代码）
- 基线 1:1 参考：`crates/app/src/layout/events.rs:2178-2243`
  - `first_imported_tid` / `origin_tid = take()` / `user_stayed_on_origin = store.active_thread_id == origin_tid`：`2179-2181`
  - `if outcome.failed_count == 0 && outcome.imported_count > 0 && user_stayed_on_origin { close_import_sessions_modal(false); select_thread(first_imported_tid) }`：`2235-2243`
  - 另：`imported_count > 0 && core_handle.is_some()` 时刷新侧栏自身搜索视图 `dispatch_search_now(0)`：`2189-2192`

**影响：**
- 成功导入一批会话（无失败、用户未切走）后，NSH 弹窗仍停留、不会自动进入首个导入会话；用户必须手动寻找并点击“已导入 · 打开”行。与基线主流程 1:1 行为不一致；同时 `import_origin_thread_id` 成为只写不读的死字段（`rg` 仅命中声明/清空/赋值 3 处），注释与实现自相矛盾。

**修复建议（`features/commands/**` 内可完成）：**
- 在 `CoreEvent::LocalSessionsImported` 观察器中先 `let origin = state.import_sessions.borrow_mut().import_origin_thread_id.take();`，在 reducer 已更新 `ui.model` 后比较 `ui.model.borrow().active_thread_id == origin`；满足 `failed_count == 0 && imported_count > 0 && stayed` 时派发 `UiIntent::CloseImportModal`（或按 Esc 栈用 `DismissOverlay(ImportSessionsModal)`）并随后派发 `UiIntent::SelectThread { host_id: None, shared_workspace_id: None, thread_id: first_imported_tid, target_seq: None }`（类型化意图，禁止 `DispatchCore`）。
- 补一组单测覆盖“stayed → 自动关闭并 SelectThread 首个导入 thread / user switched → 不劫持当前会话”。

---

## 2. P2 级发现（非阻断，建议随修复一并处理）

### P2-1 键盘选中行无自动滚动跟随（基线有 `scroll_to_item`）
- NSH 列表仅使用裸 `scroll()`，无滚动句柄/`NodeRef`/`scroll_to_index`：`palette.rs:2453-2459`；基线在选中项变化时调用 `scroll_handle.scroll_to_item(selected_index)`：`crates/app/src/layout/palette.rs:786-791`。
- `rows()` 在“全部”域默认即产出 40+ 行（`palette.rs:965-1086`），`list_h` 被 `max_list_h` 截断（`palette.rs:2154-2156`，约 9 行可视）；即便修好 P1-1 的按键路由，按 `↓` 超过一屏后选中行在屏幕外不可见，`Enter` 会执行不可见条目。
- 建议：保持选中项滚动可见（NSH 可参考 `nsh-base` `command.rs:700-745` 的 `list.scroll_to_index(selected_index, ...)` 或 `NodeRef` + `scroll_to`）并在 `choice` 变化时触发。

### P2-2 导入进行中按 `Esc` / 自定义 `open_palette_scope` 会绕过 active-import 锁并重置 `importing`
- 基线明确禁止导入中关闭：`crates/app/src/layout/compose.rs:4572-4577`、`view.rs:1190-1197`（`if !importing { close }`）。
- NSH 冻结 Esc 栈对 `import_sessions_open` 无条件返回关闭（`shell/esc_stack.rs:72-74`），reducer 已先将 `overlays.import_sessions_open = false`（`bridge/dispatch.rs:2583-2585`），随后 commands 处理器 `mod.rs:386-390` 调用 `on_closed()`，后者把 `importing=false`（`import_modal.rs:139-144`）。
- 后果：导入中按 Esc 关闭弹层并释放 `importing` 锁，Core 导入批次仍在跑；用户可立即重开（`on_opened` 重置）并再次提交同一批 (数据层 `db.import_local_session` 事务去重仍安全，`core/src/store/mod.rs:1865-1878`，但重复解析/重复回执/状态互相覆盖)。自定义 `open_palette_scope`（`mod.rs:413-426`）也直接关闭导入弹层。
- 建议：在 `DismissOverlay(ImportSessionsModal)` 处理器中若 `importing` 则重新置回 `ui.overlays.import_sessions_open = true`（保持弹层与锁，复刻基线 `!importing` 守卫），或至少在 Core 未回执前不把 `importing` 清为 false；并补“导入中 Esc 不关闭”的单测。

### P2-3 背压耗尽/通道断开/离线模式下 `scanning`/`importing` 可永久卡死，且无任何回执
- `rescan_local_sessions`/提交导入用乐观锁 `scanning/importing = true`，仅依赖 `CoreEvent::Error("ScanLocalSessions"/"ImportLocalSessions")` 或结果事件解锁（`import_modal.rs:308-353`、`mod.rs:347-358`）。
- NSH dispatch：`ScanLocalSessions` 属 idempotent 命令（`bridge/dispatch.rs:63-88`），重试 5 次耗尽后进入 idempotent 分支**直接被丢弃**，既不进 `exhausted_backpressure` 也不发 `CoreEvent::Error`（`dispatch.rs:1185-1187, 1124-1127`），`scanning` 永久为 true；`ImportLocalSessions` 为 mutating，耗尽后进入 `exhausted_backpressure` 并只弹背压 Toast（`dispatch.rs:1185-1189, 1347-1365`），也不发 `CoreEvent::Error("ImportLocalSessions")`，`importing` 永久为 true（重开/取消 exhausted 命令亦不回调本域状态）。
- 离线模式（`core.is_none()`）：`sync_overlay_transitions` 打开时不派发扫描（`mod.rs:254-268`），但 `rescan_local_sessions` 仍无条件 `dispatch(DispatchCore(ScanLocalSessions))`（`import_modal.rs:320-322`），`UiIntent::DispatchCore` 忽略 `dispatch_core_command` 的 `Err`（`dispatch.rs:3040-3041`），按钮无任何反馈；参考基线会在派发失败时回填 `error_message` 并弹 Toast（`crates/app/src/layout/import_sessions.rs:306-317, 343-352, 374-380`）。
- 建议：`!has_core` 时禁用/本地提示重新扫描与导入；对 `scanning/importing` 锁增加超时/观察 `exhausted_commands_rev`/`pending_backpressure` 解锁路径，或改由 Core 端事件/ACK 驱动状态。

### P2-4 内置动作/注册命令/文件预览所派发的 `Custom` domain/action 在当前冻结基线无任何消费方（集成空转风险）
- `palette.rs` 派发但冻结 `contracts/` 未定义、且仓库内无任何 handler 消费的自定义意图：
  - `"sidebar"/"focus_filter"`：`palette.rs:1328-1332`
  - `"composer"/"focus_input"`、`"open_model_picker"`、`"open_thinking_picker"`、`"open_agy_mode_picker"`：`palette.rs:1339-1368`
  - `"workspace"/"open_file_preview"`：`palette.rs:1574-1578`
  - 注册命令 `"palette" + spec.id`：`palette.rs:1498-1505`
- `rg` 全仓：仅 `commands` 自身 handler 匹配 `domain=="commands"`（`mod.rs:396`），其余 features 在当前基线均为占位 stub（`features/sidebar/mod.rs` 42 行等），没有任何 `register_intent_handler`。因此除 `OpenRightRoute(Files WorkspaceTree)` 外，`FilterSidebar`/`FocusComposer`/`SelectModel`/`SelectThinking`/`SelectAgyMode`（非 agy 会话会被正确 toast 拦截）、注册命令执行、File 预览跳转当前都是空转；测试 `tests.rs:280-290` 也只断言“发出了 Custom 意图”，未验证效果。
- 建议：优先使用冻结端口（如 `focus_consumers.focus_region(ShellFocusRegion::Composer/Sidebar)` 已是标准协议，避免再派发未定义 Custom）；对必须依赖 206/208/211 配合的动作（模型/档位/agy 菜单、文件预览、域命令执行）在交付说明中登记跨单契约并在集成前与对应 workorder 对齐 action 名/载荷；注册命令应至少定义统一约定的 Custom 复核器，避免静默 no-op。

### P2-5 自定义入口 `open_import_modal` / `open_palette_scope` 绕过 `ClosePalette` 的搜索失效清理，且重开时 scope 延迟
- `mod.rs:397-411` 直接把 `overlays.palette_open=false`，但不像 `UiIntent::ClosePalette`（`bridge/dispatch.rs:2541-2551`）调用 `invalidate_search_consumer_and_pump(ui, SearchConsumer::Palette)` 与清空 `transient.palette_search_results`；在飞/排队的 Palette 搜索仍会在后台推进（迟到结果虽被 reducer/状态过滤，但残留 transient 旧页、浪费 Core 请求）。
- `open_palette_scope` 在面板已打开时只更新 `pending_palette_scope`（`mod.rs:413-426`），但该值仅在 `palette_was_open == false` 的开启转移时被消费（`mod.rs:165-171`）；已打开时切换 scope 不生效且残留到下一次打开。
- 建议：这两个入口改为只设置 pending 字段后派发标准 `UiIntent::ClosePalette`/`OpenImportModal`/`OpenPalette`（或至少补齐失效清理与已打开时的即时 `set_scope`）。

### P2-6 导入弹窗与基线的展示细节缺失：`skipped_samples` / 当前工作区路径未呈现
- `skipped_samples` 仅保存不渲染（`import_modal.rs:152`；渲染只用 `skipped_count` `1075-1104`）；基线在跳过提示上以 tooltip 展示样本（`crates/app/src/layout/import_sessions.rs:881-913`）。
- `current_workspace_path` 仅用于过滤，不向用户展示当前工作区路径；基线 tooltip 显示“仅显示当前工作区的会话：{path}”（`import_sessions.rs:749-753`）。
- 建议：至少用内联副标题/提示文本展示（可点击展开），保持信息可见性 1:1。

### P2-7 Toast 回执文案与色调相对基线有偏差
- 新实现：`mod.rs:332-341`（失败+有导入 → Warning）、`import_modal.rs:97-113`（“已导入 X 个本地会话 · 跳过 Y 个重复 · 失败 Z 个”；无导入无失败 →“未导入新的本地会话”）。
- 基线：`events.rs:2194-2233`（有导入+有失败 → Info；全重复 → Info“所选 N 个会话均已导入，未重复创建”；全成功含跳过 → Success“已导入 X 个本地会话，跳过 Y 个已存在会话”；纯失败 → Error“导入失败（N 个会话未能导入）”）。
- 另基线在导入成功后会刷新侧栏搜索视图（`events.rs:2189-2192`），新版未做（可留给 206 集成，但需确认）。建议对齐文案/色调，避免 1:1 还原度扣分。

### P2-8 静态守卫覆盖偏窄 & 小量死状态/非响应式读取
- 静态字号守卫只检查字面 `.text_size(px(N))` 与 5 个禁止字符串（`tests.rs:829-880`），无法发现使用其他 <15px helper 或变量尺寸的新增调用，也无法发现 P1-1 的真实按键路由问题；同时 `forbidden_shortcut_regs` 把任何 `on_key_with("escape"` 都判违规，会阻碍按 nsh-base 模式做局域 `When::Always` 修复（需收窄为禁止根级重复绑定）。
- `CommandsFeatureState::last_seen_scan_count` 仅自增从未读取（`mod.rs:65, 323-324`），属死状态。
- 两处 overlay 外层尺寸用 `get_untracked()`（`palette.rs:1700-1701`、`import_modal.rs:424-425`），仅依赖外层 `overlay_rev/theme_mode` dynamic 重挂时刷新；窗口纯 resize 时若根组件不重渲染，卡片宽度/列表最大高度不会响应式更新（建议改用 `get()` 或由父壳 viewport 信号驱动重算）。

---

## 3. 已核验通过项（供复审对照）

1. **`SearchConsumer::Palette` 正向隔离与代际协议**：`dispatch_palette_search` 严格使用 `SearchConsumer::Palette`、`inbox_only: false`、`page_size = PALETTE_SEARCH_PAGE_SIZE (20)`（`palette.rs:27-30, 1140-1148`）；只在 `transient.palette_search_results` 落地（reducer `reducer.rs:590-595`），不写 `store.model.filter/search`；`apply_search_page` 校验 open/command mode/inbox_only/awaiting `(query,page)`/当前 query（`palette.rs:891-902`）；关闭走 `ClosePalette`/`DismissOverlay` 时 reducer 递增 generation、清 queued 与 transient（`dispatch.rs:2541-2551, 2574-2638`），debounce 任务以 `palette_search_seq` + `open_generation`/`query`/`open` 复核（`palette.rs:1201-1225`）；分页 `LoadMoreThreads` 走 `mark_awaiting(next_page)` + 去重 append（`palette.rs:918-931, 1249-1266`）；选择跳转统一走类型化 `UiIntent::SelectThread`（`palette.rs:1552-1557, 1598-1603`），无 `DispatchCore(SelectThread*)` 绕过恢复目标跟踪。
2. **五域 1:1 完整度与键盘纯逻辑**：`rows()` 单一投影同时驱动渲染/键盘/点击（`palette.rs:951-1090`），覆盖会话/消息体命中（含 FTS snippet、UTF-8 安全高亮 `render_highlighted_text:1610-1686`）、提示词锚点（含 `source_key` 防错源 `:1539-1549`）、会话改动文件 + 工作区、全部 8 个 `SettingsSection` 直达（`:1032-1061`）、23 条内置命令（元数据与 `crates/app/src/layout/palette.rs:66-230` 逐条一致）与 `PaletteCommandRegistry` 注册命令（含与内置 id 去重 `:564-590`）；`>` 命令模式只做内存过滤、不派发 SQLite/远端搜索（`plan_palette_query_change:600-615`，测试 `tests.rs:264-271`）；模糊分层打分/回绕/Tab 范围切换/IME composing 直通纯函数齐备（`palette.rs:390-451, 477-535`）。
3. **导入模态框核心状态机与去重**：状态字段与 `apply_scan_summary`/`apply_import_outcome` 与基线逐行等价（`import_modal.rs:117-187` 对照 `crates/app/src/layout/import_sessions.rs:107-145`）；平台感知路径归一化（含 Windows 盘符根 `C:\` 与大小写规则）有单测（`import_modal.rs:59-93`、`tests.rs:592-612`）；引擎/工作区/多 term 搜索过滤、多选/全选仅限 `is_importable()`、`selected_import_items()` 去重后提交、`toggle_selection` 拒绝已导入/不可导入项（`import_modal.rs:189-304`）；`importing` 期间按钮/背景遮罩/行打开均加锁（`import_modal.rs:531-537, 554-560, 673-680, 1047-1053, 362`）；归档会话守卫与 Info toast、`cx.store.toast` 复用（`mod.rs:137-143`、`import_modal.rs:365-372`，未自建 Toast 层）。
4. **弹层结构与 overlay 同步**：Palette 与 Import 均为“全窗绝对 scrim backdrop + 居中前景卡片”严格双兄弟节点（`palette.rs:2085-2114`、`import_modal.rs:1026-1056`），点击卡片不会冒泡到 backdrop；`sync_overlay_transitions` 幂等地处理开/关、初始 query/scope、过滤条件、注册命令刷新，并同时由 `overlay_rev` effect 与 `mount` 兜底（`mod.rs:161-274, 434-444, 452-455`）；`sync_overlay_composing_flag` 同步 `store.overlays.is_composing`，供父壳 IME/Esc 门禁使用（`mod.rs:145-157`）；两处 DismissOverlay 目标与父壳 `OverlayDismissTarget` 枚举严格对齐（`mod.rs:379-391`、`intent.rs:252-270`、`shell/mod.rs:131-135`）。
5. **15px/13px 字号铁律**：`UI_MIN_FONT_PX=15.0`、`CODE_MIN_FONT_PX=13.0` 与三个 helper 统一夹紧（`mod.rs:37-55`）；逐条扫描 `palette.rs`/`import_modal.rs` 所有 `.text_size(...)`：UI 文案/按钮/徽章/提示/输入框全部走 `ui_font_px`/`ui_primary_font_px` 或 `clamped_size.max(15)`，仅路径/目录片段使用 `code_font_px`（`import_modal.rs:1142-1146, 1270-1274`、`palette.rs:2434-2446`），未发现字面 `<15px` UI 字号或 `theme.fonts.meta/caption/engine_badge/micro_label` 违规调用。
6. **单次挂载细粒度响应与零原始 token 订阅**：`mount` 由父壳 `shell/overlays.rs:104-135` 单次调用；内部按 `ui_rev` 拆出 `badge_host`/`tabs_host`/`list_host`/`search_icon`/import 的 `header_host`/`filter_chips_host`/`select_all_host`/`body_host`/`footer_host`（`palette.rs:1744-1902`、`import_modal.rs:439-935`），输入框本体保持稳定不随打字卸载；`CommandsFeatureState` 经 `STORE_STATES` 随 `UiStore` 存活并在 `app_owner` 清理（`mod.rs:111-136, 289-299`）；未发现任何 per-token/逐行信号订阅或对 `RowStore` 行信号的直接读取。
7. **测试基础**：6 组单测（`tests.rs`）覆盖五域聚合+注册表去重/接受、Palette 消费隔离/代际作废/分页/关闭重开、模糊排序+高亮+键盘纯函数+IME 守卫+内存搜索、导入筛选/多选/去重/状态转换/平台路径、overlay_rev 联动+观察器+归档守卫+Esc Dismiss、静态字号/快捷键扫描；断言实质有效（非空转）。缺口已列入 P1/P2：需补“真实原生输入框按键路由（Up/Down/Esc）”、“Sidebar 错误不串台 Palette”、“导入成功自动关闭/SelectThread 首个导入项”、“导入中 Esc 不关闭”、“长列表选中滚动可见”。

---

## 4. 复审门槛清单

修复以下 3 项并附对应单测（可在同一分支追加 commit）后可进入 R-213 Round 2：
1. `Ctrl+K` 面板与导入弹窗在原生输入框聚焦期的 `Up/Down`（全平台，至少 Windows/Linux）与 `Esc`（三平台首次按键）真实可用，且不以重复全局根快捷键方式实现（P1-1）；
2. `SearchThreads` 错误归因严格隔离、不再清空其他 consumer/新查询的 Palette awaited（P1-2）；
3. `LocalSessionsImported` 补全基线自动关闭/打开首个导入会话逻辑并消费 `import_origin_thread_id`（P1-3）。

P2 项建议顺带处理 P2-1（选中滚动可见）、P2-2（导入中 Esc 锁）以及 P2-4 的跨单动作契约登记；其余可在后续集成单中确认。
