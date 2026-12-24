# `nsh-platform-windows` 精准补丁清单（工单 202）

本文记录面向 vendored `third_party/nsh/nsh-platform-windows` 的全部 Windows 平台定向补丁，所有改动严格对齐架构定案 `.workorders/200/DECISION-MEMO.md` 第 1 章（§1.1–§1.5），不改动上游公开跨平台契约或既有同步恢复路径。

---

## §1.1 `Input::insert_text` 原子插入、零余量守卫与一次撤销回归（`src/text_input.rs`）

- **依据**：`.workorders/200/DECISION-MEMO.md` §1.1
- **改动位置**：
  - `third_party/nsh/nsh-platform-windows/src/text_input.rs`
    - `insert_text(view: &NshView, text: &str)`
- **改动内容**：
  1. 在计算 `pasted` 与 `\n -> \r` 后，提前通过 `input.fit(&replaced)` 核算当前选区替换后的可插入内容；当 `fitted.is_empty() && start == end`（含 `max_length` 零余量场景）时直接返回，不触发 `EM_REPLACESEL`，避免零余量无效操作发出多余 `ChangeText` 或污染 RichEdit 撤销/重做栈。
  2. 在 `replace_selection(&input, fitted)` 后、`process` 前补齐第二次 `input.send(EM_STOPGROUPTYPING, 0, 0)`，与插入前的 `EM_STOPGROUPTYPING` 成对隔离，确定性保证采纳后紧跟的键盘输入（如键入 `B`）不会与本次采纳合并为同一撤销组。
- **新增单元测试**：
  - `text_input::tests::insert_text_command_atomic_undo_and_edge_cases`（沿用独立子进程 `run_in_own_process` 避免 `msftedit.dll` 跨线程撤销丢记录）：覆盖真实 `MountItem::Command(Command::InsertText)` 在单行与多行下的完整链路——键入 `A` → 采纳 `"中😀\n文"` → 键入 `B` → 连续 3 次 Ctrl+Z 依次回到 `A+候选`、`A`、`""` 与 3 次 Ctrl+Y 反序重做；单独采纳一次 Ctrl+Z 回到 `A`；中段选区替换保留两侧与 UTF-16 选区偏移；代理对 + `max_length` 截断与零余量拒插；只读模式与 IME 组合态拒插均不发 `ChangeText` 且保留既有撤销/重做栈。

---

## §1.2 最大化双标题栏按钮动态材质失效修复（`src/shell.rs`）

- **依据**：`.workorders/200/DECISION-MEMO.md` §1.2
- **改动位置**：
  - `third_party/nsh/nsh-platform-windows/src/shell.rs`
    - `material_changed(before: Option<&Attrs>, after: &Attrs) -> bool`
- **改动内容**：
  - 在 `material_changed` 比较条件中补齐 `|| bare_when_zoomed(b) != bare_when_zoomed(after)`，确保在同一可用系统材质（Mica / Acrylic）下仅切换标题栏样式（`TitleBarStyle::Hidden` ↔ `TitleBarStyle::Default`）且窗口处于最大化时仍触发 `set_material` 刷新 DWM `DWMWA_NCRENDERING_POLICY`、`DWMWA_WINDOW_CORNER_PREFERENCE` 与 `DwmExtendFrameIntoClientArea`，并同步更新 `zoomed_material`。
  - 完整保留 `WS_SYSMENU`、`WM_NCPAINT` 与 Windows 11 Snap Layouts（`HTMINBUTTON` / `HTMAXBUTTON` / `HTCLOSE`）命中测试。
- **新增单元测试**：
  - `shell::tests::material_updates_when_title_bar_toggles_bare_when_zoomed`：覆盖同一可用系统材质下隐藏↔系统标题栏切换、无材质切换、纯透明窗及非透明有阴影无框窗的 `material_changed` 与 `bare_when_zoomed` 行为。

---

## §1.3 透明窗最小化/还原快路守卫与阶段诊断埋点（`src/app_window.rs`、`src/gfx.rs`、`src/render.rs`、`src/surface.rs`）

- **依据**：`.workorders/200/DECISION-MEMO.md` §1.3
- **改动位置**：
  - `third_party/nsh/nsh-platform-windows/src/app_window.rs`
    - `prepared_frame_valid(window: &AppWindow, pixels: (u32, u32), scale: f32) -> bool`
    - `device_lost`、`prepare_growth`（两处 `prepared_size` 写入点）、`WM_SIZE` 快路、`release_surface`
  - `third_party/nsh/nsh-platform-windows/src/gfx.rs`
    - `SwapChain::id`、单调链序号 `NEXT_CHAIN_ID`、`SwapChain::new` / `made` / `present` / `Drop` 的 `log::trace!` 埋点
  - `third_party/nsh/nsh-platform-windows/src/render.rs`
    - `frame` 与 `window_frame` 中 `deferred`、`layer_present`、`base_present`、`backdrop_placement` 的 `log::trace!` 埋点
  - `third_party/nsh/nsh-platform-windows/src/surface.rs`
    - `release_surface` 的 `log::trace!` 埋点
- **改动内容**：
  - 完整保留既有同步还原 `paint` 与 `prepared_size` 机制，不引入异步等待、常驻隐藏交换链、轮询或 `Sleep`。
  - 加固 `app_window::WM_SIZE` 的 `prepared_size` 快路：仅当 `window.scale` 与 `window.target_scale` 均匹配当前 DPI 且 `window.swap` 存在、未过期（`!chain.stale()`）、已呈现帧（`chain.shows_a_frame()`）且尺寸等于 `pixels` 时才允许跳过重绘；并在 `app_window::device_lost` 中同步清空 `window.prepared_size`。
  - 为 `release → create → binding_commit → deferred/ready → layer_present → base_present → backdrop_placement` 全链路补充零开销 `log::trace!` 诊断日志（含单调 `chain_id` 与 `hwnd`）。
- **新增单元测试**：
  - `app_window::tests::prepared_frame_fast_path_requires_live_presented_swap_matching_size_and_dpi`：验证无有效交换链、尺寸或 DPI 失配以及 `device_lost` 后均拒绝走 `prepared_size` 跳过重绘，仅有效已呈现交换链且尺寸/DPI 一致时返回 `true`。

---

## §1.4 系统托盘动态菜单竞态修复与可选双击激活开关（`src/chrome.rs`、`src/tray.rs`、`src/window.rs`、`src/app_window.rs`、`src/app.rs`、`src/surface.rs`）

- **依据**：`.workorders/200/DECISION-MEMO.md` §1.4
- **改动位置**：
  - `third_party/nsh/nsh-platform-windows/src/chrome.rs`
    - `NEXT_POPUP_EPOCH` / `next_popup_epoch`、`Chrome::popup_epoch`、`Popup::{owner, post_hwnd, icon_sources}`
    - `post_popup(hwnd: HWND, epoch: usize)`、`popup`、`take_ready_popup`、`show_popup(surface: &Rc<Surface>, hwnd: HWND, epoch: usize)`
    - `close_app_popup`、`close_edit_menu`、`tray_changed`、`tray_removed`
    - `MenuShapeToken`、`menu_shape`、`TrayMenu::{epoch, valid}`、`update_tray_entries`
  - `third_party/nsh/nsh-platform-windows/src/window.rs`、`src/app_window.rs`
    - `WM_NSH_MENU` 分发入口透传 `wparam.0`（保留宿主转交焦点窗逻辑，不强判展示 HWND == 投递 HWND）
  - `third_party/nsh/nsh-platform-windows/src/tray.rs`
    - `set`、`destroyed`、`is_primary_activation`、`message`
  - `third_party/nsh/nsh-platform-windows/src/app.rs`、`src/surface.rs`
    - `AppOptions::tray_double_click`（默认 `false`）、`Surface::tray_double_click`
- **改动内容**：
  1. **`popup_epoch` 代际校验**：UI 线程全局单调非零令牌（保留 `0` 为无效），随 `WM_NSH_MENU` 的 `WPARAM` 投递；`take_ready_popup` 在 `take` 前校验当前代与 `owner == surface.key()`，彻底阻止已过期的图标就绪/超时消息提前弹出后入队菜单；重入队先清理旧 `popup_icons`，`tray_changed` 在图标源未变时原地更新 `items` 避免高频刷新饿死打开，图标源变化时保留原屏幕锚点重走加载。
  2. **托盘换 Owner 与清理安全**：`tray::set`（含 `None`、换 owner、空菜单）与 `tray::destroyed` 均在退出 `ITEM` 的 `RefCell` 借用后再对旧 owner 调用 `chrome::tray_removed`，并保留同一 owner 下原有 `opening` 弱指针保护。
  3. **动态更新原子性与完整 `menu_shape`**：`update_tray_entries` 仅在每项 `GetMenuItemInfoW` 与 `SetMenuItemInfoW` 均成功时原子提交新 `entries`；失败、异形或 `tray_removed` 时先清空 `entries`、置 `valid = false`、释放 `RefMut` 后再调 `EndMenu`，且 `show_popup` 仅在同代有效时派发选中动作；`menu_shape` 补全分隔符、子菜单标题/启用态及操作项/子菜单图标变化判定。
  4. **私有 vendor `tray_double_click` 选项**：在 `AppOptions` 新增默认 `false` 的 `pub tray_double_click: bool`（不改跨平台 `nsh_core::desktop::Tray`）；开启后 `tray::message` 仅认 `WM_LBUTTONDBLCLK || NIN_KEYSELECT` 为主激活，忽略单击 `NIN_SELECT`，完整保留 `WM_CONTEXTMENU` 右键菜单与 `TaskbarCreated` 重建。
- **新增 / 扩展单元测试**：
  - `chrome::tests::a_tray_menu_set_again_keeps_its_shape_unless_its_items_change`（扩展分隔符、操作项图标、子菜单标题/启用态/图标变更校验）
  - `chrome::tests::stale_popup_epoch_does_not_open_next_queued_menu`
  - `chrome::tests::tray_changed_keeps_epoch_when_icons_unchanged_and_requeues_when_icons_change`
  - `chrome::tests::update_tray_entries_is_atomic_and_clears_on_failure`
  - `chrome::tests::tray_removed_invalidates_open_tray_menu_entries`
  - `tray::tests::primary_activation_respects_double_click_option`
  - `tray::tests::tray_double_click_ignores_single_click_and_activates_on_double_click_or_key`
  - `tray::tests::switching_tray_owner_clears_previous_owner_pending_menu`

---

## §1.5 多行中文浮层淡出 `should_reframe` 守卫（`src/popup.rs`）

- **依据**：`.workorders/200/DECISION-MEMO.md` §1.5
- **改动位置**：
  - `third_party/nsh/nsh-platform-windows/src/popup.rs`
    - `should_reframe(rescaled: bool, contains: bool, oversized: bool, fading_out: bool) -> bool`
    - `follow(surface: &Surface, popup: &Popup)`
- **改动内容**：
  - 提炼私有纯函数 `should_reframe(rescaled, contains, oversized, fading_out) = rescaled || !contains || (oversized && !fading_out)`，在 `follow` 中结合确定性退出生命周期信号 `crate::transition::animating_out(&popup.view)` 调用：仅在退出淡出期延迟“仅因过大而缩框”，不阻断内容增长、宿主移动或 DPI 变化。
- **新增单元测试**：
  - `popup::tests::should_reframe_defers_shrink_only_while_fading_out`

---

## 独立单测夹具本地化（`tests/fonts/`、`src/text.rs`、`src/text_input.rs`）

- **背景**：上游单测中存在 3 处指向 vendor 目录外部相对路径的 `include_bytes!` 字体夹具，导致独立执行 `cargo test --manifest-path third_party/nsh/nsh-platform-windows/Cargo.toml` 时找不到文件。
- **改动位置**：
  - 新增夹具：`third_party/nsh/nsh-platform-windows/tests/fonts/AdwaitaSans-Var-Subset.ttf`、`third_party/nsh/nsh-platform-windows/tests/fonts/Pacifico-Regular.ttf`（自上游快照 `.workorders/nsh-upstream-ref` 原样复制）。
  - `third_party/nsh/nsh-platform-windows/src/text.rs`：将 `../../nsh-platform-web/tests/fonts/AdwaitaSans-Var-Subset.ttf` 与 `../../../examples/gallery/fonts/Pacifico-Regular.ttf` 更新为 `../tests/fonts/AdwaitaSans-Var-Subset.ttf`、`../tests/fonts/Pacifico-Regular.ttf`。
  - `third_party/nsh/nsh-platform-windows/src/text_input.rs`：将 `../../../examples/gallery/fonts/Pacifico-Regular.ttf` 更新为 `../tests/fonts/Pacifico-Regular.ttf`。

