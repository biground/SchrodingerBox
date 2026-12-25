# 独立代码审查任务书：`R-202`（工单 202）

## 审查对象与红线
- **工单编号**：`202`（Stage 1 大模块 #2：`nsh-platform-windows` 精准补丁包 §1.1–§1.5）
- **候选 HEAD SHA**：`e0de56281b750207df4b8303b3be2df20620dd8a`
- **基准提交**：`e96e25fb10bb58456249210c78d93ae5516c30a9` (`feat/nsh-migration`)
- **Worktree 路径**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench.worktrees\wo__202-nsh-windows-patches`
- **只读与禁编译红线**：严禁修改任何文件；严禁运行 `cargo build/check/test`（主监督 S 已实测 `cargo check -p workbench-app-nsh --tests` EXIT=0 且独立 `cargo test --manifest-path third_party/nsh/nsh-platform-windows/Cargo.toml ...` 8/8 新增单测全绿，工作树干净）。

## 重点实证核查项（严格对照 `.workorders/200/DECISION-MEMO.md` §1）
1. **白名单与 lints**：仅修改 `third_party/nsh/nsh-platform-windows/**` 与 `third_party/nsh/PATCHES_WINDOWS.md`；零修改 `nsh-base` / `crates/**` / 根 `Cargo.toml`。
2. **§1.1 `text_input.rs`**：`insert_text` 零余量拦截与 `EM_STOPGROUPTYPING` 撤销组隔离及真实命令链单测。
3. **§1.2 `shell.rs`**：`material_changed` 补齐 `|| bare_when_zoomed(b) != bare_when_zoomed(after)`，且未破坏 `WS_SYSMENU` / `WM_NCPAINT` / Win11 Snap Layouts。
4. **§1.3 `app_window.rs` / `gfx.rs` / `render.rs` / `surface.rs`**：`prepared_frame_valid` 快路与 `device_lost` 清理及 trace 日志，无多余异步等待或 Sleep。
5. **§1.4 `chrome.rs` / `tray.rs` / `window.rs` / `app_window.rs` / `app.rs`**：
   - `popup_epoch` 代际校验（`WPARAM` 传递、`show_popup` 校验代际与 owner，保留焦点窗转交不强判展示 HWND == 投递 HWND）；
   - `tray.rs` 换 owner 时退出 `ITEM` 借用后再对旧 owner 调 `tray_removed`，防 `RefCell` 重入 panic；
   - `chrome.rs` `update_tray_entries` 原子性（Get/Set 失败清 entries 释 RefMut 再 EndMenu）+ `MenuShapeToken` 覆盖分隔符/子菜单标题/图标变更；
   - `AppOptions::tray_double_click` 默认 `false` 且启用时用 `WM_LBUTTONDBLCLK || NIN_KEYSELECT`、忽略单击 `NIN_SELECT`。
6. **§1.5 `popup.rs`**：`should_reframe(rescaled, contains, oversized, fading_out)` 仅在可判定淡出期延迟“仅因过大缩框”。

## 期外豁免与规模边界
- `crates/app-nsh/src/main.rs` 启用 `tray_double_click: true` 归属 `205`/集成接线（本单严格限白名单 `third_party/nsh/nsh-platform-windows/**`）。
- 仅在真机录得还原空帧闪烁才启用的 `pending_base` 条件补丁按定案 §1.3 留待实机证据触发。

## 三级机读裁决格式（强制）
最终回复**第一行**必须严格为以下三者之一：
- `REVIEW 202 e0de56281b750207df4b8303b3be2df20620dd8a approve`
- `REVIEW 202 e0de56281b750207df4b8303b3be2df20620dd8a approve_with_notes`
- `REVIEW 202 e0de56281b750207df4b8303b3be2df20620dd8a request_changes`
