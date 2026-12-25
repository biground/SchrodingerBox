REVIEW 202 e0de56281b750207df4b8303b3be2df20620dd8a approve_with_notes

## 审查范围与只读核验
- 全程只读（仅 `git diff/log/show`、`grep`、`read`），未修改任何文件，未运行任何 `cargo` 命令。
- Worktree `wo__202-nsh-windows-patches`：HEAD = `e0de56281b750207df4b8303b3be2df20620dd8a`，`git status --porcelain` 为空；区间为 `e96e25f..e0de562` 共 3 个提交（`9253590` / `521f8bc` / `e0de562`）。

## 逐项实证

**1. 白名单与 lints — 通过**
`git diff --name-only` 16 个文件全部落在 `third_party/nsh/nsh-platform-windows/**`（`Cargo.toml`、`src/{app,app_window,chrome,gfx,popup,render,shell,surface,text,text_input,tray,window}.rs`、`tests/fonts/*.ttf`）与 `third_party/nsh/PATCHES_WINDOWS.md`。零改动 `nsh-base`、`crates/**`、根 `Cargo.toml`。新增代码无 `dbg!/println!/todo!/Sleep/thread::sleep`。

**2. §1.1 `text_input.rs` — 通过**
`insert_text` 先 `pasted` + `\n→\r`，再 `input.fit(&replaced)`（按当前选区余量按字符裁剪，`text_input.rs:608`），`fitted.is_empty() && start == end` 直接返回，因此零余量/只读/IME 组合态均不进入 `EM_STOPGROUPTYPING`→`EM_REPLACESEL`，不产生 `ChangeText`、不污染撤销栈。单测 `insert_text_command_atomic_undo_and_edge_cases` 走真实 `MountItem::Command(Command::InsertText)`（`mount.rs:877` 派发到 `insert_text`），`run_in_own_process` 门控串与测试路径完全一致；覆盖 A→采纳→B 三次撤销/重做序、单独采纳单次撤销、中段选区+UTF‑16 caret、代理对 + `max_length:3` 截断、零余量、只读、IME，并断言有效插入只发 1 条 `ChangeText`。

**3. §1.2 `shell.rs` — 通过**
`material_changed` 仅新增 `|| bare_when_zoomed(b) != bare_when_zoomed(after)`；`set_material`/`zoom_changed` 仍按 `bare_when_zoomed(attrs) && IsZoomed(hwnd)` 重算并刷新 `zoomed_material`。未触碰 `WS_SYSMENU`、`WM_NCPAINT`、`HTMAXBUTTON` 等 Snap Layouts 命中路径。新增测试覆盖同材质隐藏↔系统标题栏、无材质、纯透明、非透明有影无框。

**4. §1.3 `app_window.rs`/`gfx.rs`/`render.rs`/`surface.rs` — 通过**
未引入 `pending_base`（按定案留待实机证据）、未新增异步等待/轮询/Sleep。新增 `prepared_frame_valid` 要求 `window.scale == dpi`、`target_scale ≈ dpi`、`!chain.stale() && chain.shows_a_frame() && chain.size == pixels`（`window_frame` 在 render.rs:2953 回写 `target_scale`，快路仍可命中）；`device_lost` 清 `prepared_size`；`prepare_resize`/`prepare_growth` 增加 `!chain.stale()`；`release → create → binding_commit → deferred → layer_present → base_present → backdrop_placement` 均有 `log::trace!`，单调 `chain_id`（`NEXT_CHAIN_ID` 从 1 起）+ `hwnd`。`SwapChain` 新增 `Drop` 埋点与 `id()` 无副作用。

**5. §1.4 托盘/菜单 — 通过**
- 代际：`NEXT_POPUP_EPOCH` 为 UI 线程 thread_local 全局单调非零；`post_popup` 经 `WPARAM(epoch)` 传递，`window.rs:1746` 与 `app_window.rs:1642` 两入口透传 `wparam.0`，`take_ready_popup` 在 `take` 之前校验 `epoch != 0 && popup_epoch == epoch && popup.owner == surface.key()`（`Surface::key()` 来自全局原子 `NEXT_KEY`，防 HWND 重用），并保留 `focused_hwnd().unwrap_or(hwnd)` 的焦点窗转交，不强判展示 HWND == 投递 HWND。
- 重排队：`popup()` 先 `popup_icons.clear()`；`tray_changed` 在 `icon_sources` 相同只替换 `items`（保留 epoch 与原锚点），不同则用 `post_hwnd` 重排并保留 `PopupAnchor`。
- 借用安全：`tray::set` 的 `None`/换 owner 路径、`tray::destroyed` 均先 `take()` 出 `ITEM`（退出 `RefMut`）再对旧 owner 调 `tray_removed`；同一 owner 下不重置 `opening`。
- 原子性：`update_tray_entries` 逐项 Get+Set 全部成功才整体提交 `entries`，否则清空；`tray_changed` 在 `!valid`/异形/失败时清 `entries`、置 `valid=false`、释放 `RefMut` 后才 `EndMenu`；`show_popup` 结束时仅 `open.valid && open.epoch == epoch` 才取回 `entries`。
- `MenuShapeToken` 覆盖 Separator（与 `append` 的 `last_separator` 折叠规则逐行对齐）、Action 图标、Submenu 标题/`enabled`/图标。
- `tray_double_click`：`AppOptions` 默认 `false`，`AppView::new` 注入 `Surface`；`is_primary_activation` 启用时仅认 `WM_LBUTTONDBLCLK || NIN_KEYSELECT`，单击 `NIN_SELECT` 全静默，`WM_CONTEXTMENU` 与 `TaskbarCreated` 保留。单测覆盖单击 0 / 双击 1 / 键盘 1 / 右键仅开菜单与换 owner 清理。

**6. §1.5 `popup.rs` — 通过**
`should_reframe(rescaled, contains, oversized, fading_out) = rescaled || !contains || (oversized && !fading_out)` 与定案公式逐字一致；`fading_out` 取自 `transition::animating_out(&popup.view)`（`live.dying() || ancestor_dying()`，可判定的退场动画生命周期，非猜测）。测试覆盖全部真值表分支。

**附加项**：`tests/fonts/AdwaitaSans-Var-Subset.ttf`、`Pacifico-Regular.ttf` 与 `.workorders/nsh-upstream-ref` 源文件 SHA256 完全一致（`1e90bd76…` / `5b6c0d53…`）；`Cargo.toml` 追加空 `[workspace]` 仅服务独立单测，不改依赖。

## Notes（非阻断，供 S / 后续工单留痕）
1. **§1.1 第二次 `EM_STOPGROUPTYPING`**：定案要求「仅当后续键入与采纳合并真实失败」才补。实现为无条件成对发送，且未记录失败复现证据。语义上幂等且新测试已锁定撤销边界，风险低，但建议在 `PATCHES_WINDOWS.md` 注明这是预防性隔离而非复现驱动。
2. **§1.3 `prepared_size.take()` 求值顺序变化**：原先被 `paintable &&` 短路，现在无条件取走。最小化/不可绘制窗口会丢弃缓存值，还原时走同步 `paint`（不增加异步等待，方向保守），但属于超出定案字面的行为变化，建议实机 100 次最小化↔还原对照时一并确认无额外整帧重绘抖动。
3. **`tray_double_click` 与 `NOTIFYICON_VERSION_4`**：`tray.rs` 明确发送 `NIM_SETVERSION(NOTIFYICON_VERSION_4)`，而 v4 下资源管理器通常以 `NIN_SELECT` 回报左键，`WM_LBUTTONDBLCLK` 是否仍作为 lParam 低字投递需实机确认。实现与定案一致、单测无法覆盖 OS 投递语义，建议 S 在实机验收中优先验证「双击恢复 1」，若实测不投递则需改用连续 `NIN_SELECT` 时间戳或降版本，属 205 集成决策。
4. **`collect_menu_icons` 与 `append` 的图标集合差异**：`each_icon` 会收集 `unsupported(role)` 动作的图标，而 `append` 跳过该项，理论上会多等一个永不加载的源（仅触发 `ICON_WAIT` 超时路径并可能引起多余重排队）。属上游既有模式沿用，非本单引入。
5. **trace 记录粒度**：定案要求记录「失败类型及 QPC 时间」；失败类型沿用既有 `log::warn!("present failed: {err}")`，时间戳依赖日志后端而非显式 QPC 字段，实机取证时需确认日志器带毫秒时间戳即可满足顺序取证。
6. **`crates/app-nsh/src/main.rs` 启用 `tray_double_click: true`** 不在本单白名单内（归属 205/集成接线），本 worktree 中该选项保持默认 `false`，与豁免说明一致。
