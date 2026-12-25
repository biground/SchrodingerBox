开始前必须先阅读 `C:\Users\cyt4b\.agents\skills\workorder\references\worker-discipline.md` 并严格遵守全部执行者宪法！

# 工单 202 | Stage 1 大模块 #2：`nsh-platform-windows` 精准补丁包（按 200 定案 §1 实施）

## 绝对红线（必读）
1. **严禁自行运行 `cargo build` / `cargo check` / `cargo test` / `cargo metadata`**！由主监督 S 统一串行以 `CARGO_BUILD_JOBS=2` 编译与运行测试并回传结果。
2. **严格遵守白名单**：仅允许修改 `third_party/nsh/nsh-platform-windows/**` 与新增 `third_party/nsh/PATCHES_WINDOWS.md`。**绝对不要触碰 `third_party/nsh/nsh-base/**`、`third_party/nsh/README.md`、`crates/**`、`Cargo.toml`**（避免与并发的 203/204 冲突）。
3. **严格遵循架构定案**：请完整阅读 `C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\200\DECISION-MEMO.md` 第 1 章（§1.1–§1.5）并逐项精准落地，禁止凭臆测扩大补丁范围！

## 具体实施项（严格对齐 `.workorders/200/DECISION-MEMO.md` §1）

### §1.1 `Input::insert_text` 原子插入与一次撤销回归验证（不新增框架命令）
- 按定案 §1.1，上游已有 `ElementRef::insert_text` / `Command::InsertText` / `text_input.rs:2447-2466`（基于 `ITextServices2` + `TM_MULTILEVELUNDO` + `EM_STOPGROUPTYPING` + `EM_REPLACESEL(wParam=1)`）。
- 检查 `third_party/nsh/nsh-platform-windows/src/text_input.rs:2447-2466`：
  - 确认采纳后若紧跟键盘输入是否会被 RichEdit 合并到同一撤销组；如在 `replace_selection` 后增加一次 `EM_STOPGROUPTYPING`（紧接 `replace_selection` 后、`process` 前）能确定性隔离后续键入与采纳动作，则做该最小加固（或在单元测试中实证验证）。
  - 沿用 `text_input.rs:10638-10656, 11214-11374` 的既有测试模式，新增覆盖真实 `insert_text` 命令链路的单元测试：输入 `A` → `insert_text("中😀\n文")` → 键入 `B` → 连续 Ctrl+Z 依次回到 `A+候选` → `A` → 初始值，重做反序；单次采纳后一次 Ctrl+Z 回到 `A`；以及中段替换选区、代理对、只读/IME 组合态拒插不污染撤销历史。

### §1.2 最大化双标题栏按钮动态材质失效修复（`src/shell.rs`）
- 按定案 §1.2 定位的精确缺口：修改 `third_party/nsh/nsh-platform-windows/src/shell.rs` 中的 `fn material_changed(before: Option<&Attrs>, after: &Attrs) -> bool`（`:773-780, 957-963` 附近）：
  - 在原有比较条件上补齐 `|| bare_when_zoomed(b) != bare_when_zoomed(after)`，确保同一 Mica/Acrylic 材质下仅切换标题栏样式（Hidden ↔ System）且窗口已最大化时也能重新触发 `set_material` 计算与 DWM 非客户区刷新。
  - **严禁**全局清除 `WS_SYSMENU` 或吞掉全部 `WM_NCPAINT`，完整保留 Windows 11 Snap Layouts（`HTMINBUTTON`/`HTMAXBUTTON`/`HTCLOSE`）命中测试、Alt+Space、边缘缩放。
  - 扩展 `shell.rs` 单元测试（`:1392-1402, 1486-1511, 1717` 附近），覆盖同一可用系统材质下切换隐藏↔系统标题栏、纯透明、非透明有影、无材质等场景。

### §1.3 透明窗最小化/还原闪烁（按定案 §1.3：保留同步路径 + 最小可测性/安全守卫）
- 按定案 §1.3：当前 `window.rs` 与 `app_window.rs` 已有同步还原 `paint` 与 `prepared` 快路，不要盲目加异步等待、常驻隐藏交换链、轮询或 Sleep。
- 核查 `src/app_window.rs` 的 `prepared` 尺寸快路，确保仅在已呈现、交换链有效、尺寸与 DPI 一致时跳过重绘；核查 `src/gfx.rs` / `src/render.rs` 是否有清晰的还原阶段日志埋点（`log::trace!`）供后续真机复现诊断，不破坏既有同步恢复单测（`surface.rs:4118-4203`、`app_window.rs:3473-3587`）。

### §1.4 系统托盘动态菜单竞态修复 + 可选双击激活开关（`src/chrome.rs`、`src/tray.rs`、`src/window.rs`、`src/app_window.rs`、`src/app.rs`）
严格落实定案 §1.4 的全部 4 处修补：
1. **`popup_epoch` 代际校验防过期消息提前弹出下一个菜单**：
   - 在 `src/chrome.rs`（`:592-625` 等处）为 Chrome 状态增加 `popup_epoch: Cell<usize>`（每次排队、取消或替换递增，避开 0），将 `post_popup(hwnd: HWND, epoch: usize)` 通过 `WPARAM` 传递 epoch；
   - `show_popup(surface: &Rc<Surface>, hwnd: HWND, epoch: usize)` 在 `take` 待开菜单前校验 `epoch` 与 owner 有效性，过期直接丢弃；同步更新 `src/window.rs:1746` 与 `src/app_window.rs:1612` 两处 `WM_NSH_MENU` 分发入口（保留宿主转交焦点窗逻辑，不强判展示 HWND == 投递 HWND）。
   - 重新排队时撤销旧图标加载；图标源未变时仅原地更新 items，避免高频刷新饿死菜单弹出。
2. **托盘换 Owner 时安全清理旧 Owner（`src/tray.rs:124-161`）**：
   - 在切换 `ITEM` 的 `surface` owner 前先保存旧 `Weak<Surface>`，**退出 `ITEM` 的 `RefCell` 借用后**对旧 owner 调用 `crate::chrome::tray_removed(&old_surface)`，彻底清理旧 pending 与打开跟踪；保留同一 owner 下的 `opening` 指针保护，避免每次 `SetTray` 无故重置 `opening`。
3. **动态更新菜单原子性 & `menu_shape` 完整判定（`src/chrome.rs:824-857`）**：
   - 修改已有打开菜单时，仅当每项 Win32 `GetMenuItemInfoW` / `SetMenuItemInfoW` 均成功才更新对应的 `entry`；若失败、异形或移除，先清空可派发 `entries`、释放 `RefMut` 后再调 `EndMenu`，且仅同代有效时派发选中动作；
   - 补全 `menu_shape` 对分隔符、子菜单标题及已显示图标变化的检测，变化时按结构变更关闭，下次以新菜单打开。
4. **私有 vendor `tray_double_click: bool` 选项**：
   - 在 `nsh-platform-windows` 的 `AppOptions` 新增默认 `false` 的 `pub tray_double_click: bool`（不改跨平台 `nsh_core::desktop::Tray` 结构，保持上游 `Default` 行为零回归）；
   - 当 `tray_double_click == true` 时，`tray.rs` 消息处理将主激活判定改为 `WM_LBUTTONDBLCLK || NIN_KEYSELECT`，忽略单击 `NIN_SELECT`，完整保留 `WM_CONTEXTMENU` 右键开菜单与 `TaskbarCreated` 重建。
5. **单元测试**：扩展 `chrome.rs`（`:3687, 4564, 4612` 附近）与 `tray.rs` 单测，覆盖 `A ready -> B queued -> A timeout` 过期消息丢弃、同形更新失败回滚、`menu_shape` 分隔符/子菜单标题/图标变更检测、`tray_double_click` 单击忽略/双击与键盘激活判定。

### §1.5 多行中文浮层淡出 `should_reframe` 守卫（`src/popup.rs`）
- 按定案 §1.5，在 `src/popup.rs` 提炼纯函数 `fn should_reframe(rescaled: bool, contains: bool, oversized: bool, fading_out: bool) -> bool`（`rescaled || !contains || (oversized && !fading_out)`），确保仅在可明确判定的淡出期延迟“仅因过大而缩框”，不阻断内容增长、DPI 变化或宿主移动，并补齐单元测试。

### 记录文档
- 创建 `third_party/nsh/PATCHES_WINDOWS.md`，逐条记录 `202` 修改的文件、函数、设计依据（引用 `.workorders/200/DECISION-MEMO.md` §1）及新增单元测试清单。

## 验收标准
1. 严格遵守白名单（仅 `third_party/nsh/nsh-platform-windows/**` 与 `third_party/nsh/PATCHES_WINDOWS.md`），不破坏 `nsh-platform-windows` 任何已有公开签名或上游单测。
2. 逐项实现 §1.1–§1.5 及完整单元测试，遵循 `nsh-platform-windows` 自身的 `[lints.rust]`（`missing_docs = "warn"`、`unreachable_pub = "deny"`、`private_interfaces = "deny"`）——务必检查所有新增 `pub` 项带文档注释且无 `unreachable_pub` / `private_interfaces` 违例！
3. 在 worktree (`wo/202-nsh-windows-patches`) 提交干净 commit（**严禁运行 cargo**），回报 `HEAD SHA`、改动文件清单与新增单测列表。
