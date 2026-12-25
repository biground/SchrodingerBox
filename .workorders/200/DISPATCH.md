你是本仓库（`gpui-harness-workbench` / SchrodingerBox）全量迁移至 Native Shell (`longbridge/nsh` v0.11.0) 的**首席架构官与疑难特性审批官（GPT 6.3 Astra Ultra）**。

## 铁律与只读边界
1. **严禁修改任何业务源码**，**严禁运行 `cargo build` / `cargo check` / `cargo test`**（由主监督 S 统一串行控制编译）。
2. 本次为只读深度源码排查与架构定案。请你同时实证读取：
   - 现有 GPUI 前端源码：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\crates\app\src\`
   - 上游 NSH 源码快照（v0.11.0 @ `ab16019`）：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\nsh-upstream-ref\`
3. 目标还原度：**95%–97% 上限**。任何无法 1:1 在 NSH 原生实现的特性，必须明确给出「精准框架补丁方案」或「经你正式批准的可落盘替代/降级方案（含取舍理由、交互还原度估算与可机测验收标准）」，供后续 Neon high 执行者严格照章落地。

## 必须逐项给出精确落盘方案的 6 大攻坚议题

### 议题 1：`nsh-platform-windows` 精准补丁规格（面向工单 `202`）
请实证检查 `nsh-upstream-ref/crates/nsh-platform-windows/src/`（`text_input.rs`、`richedit.rs`、`window.rs`、`chrome.rs`、`backdrop.rs`、`tray.rs`、`popup.rs`）及 `nsh-core` 输入 API，给出以下 5 项补丁的精确文件位置、数据结构/API 签名与最小修改方案：
1. **`Input::insert_text`（原子撤销）**：采纳内联预测后，一次 `Ctrl+Z` 可完整撤销插入文本（检查 Win32 RichEdit `EM_REPLACESEL(TRUE)` / `ITextDocument::BeginEditCollection` / Edit 控件撤销栈行为，明确是否需同时在 `nsh-core` 新增命令或扩展现有 `Input` handle API）。
2. **Windows 无边框 + 透明背景最大化双标题栏按钮缺陷**：核查 `window.rs` / `chrome.rs` 的 `WM_NCCALCSIZE` / `WS_CAPTION` / `WS_SYSMENU` / `DwmExtendFrameIntoClientArea` 处理，确认缺陷根因与精确修法。
3. **透明窗最小化/还原闪烁**：核查 `window.rs` / `compose.rs` / `surface.rs` / `backdrop.rs` 在 `WM_SIZE` / `SW_RESTORE` / `WM_PAINT` 的首帧绘制时机与修复方案。
4. **系统托盘菜单动态更新竞态**：核查 `tray.rs` 与 `chrome.rs`（`tray_changed` / `opening` / 异步菜单重建）是否存在竞态或失效句柄，给出精确修复方案。
5. **多行中文弹窗淡出抖动**：核查 `popup.rs` / `animation.rs` / `text_input.rs` 在 IME 或多行 CJK 文本浮层淡出时的布局/重绘抖动根因与修复方案。

### 议题 2：`nsh-base` `TextView` 精准补丁规格（面向工单 `203`）
请对照 `crates/app/src/thread/annotations.rs` 与 `nsh-upstream-ref/crates/nsh-base/src/text_view/`（`view.rs`、`search.rs`、`document.rs`、`selection.rs`、`markdown/offsets.rs`、`markdown/incremental.rs`）：
1. 设计 **多色持久化 `RangeHighlight`** API（复用/扩展 `search.rs` 的块级切分避免整篇重排，支持颜色、ID、hover/active 态与点击回调，避免每帧重新解析 Markdown）。
2. 设计 **Markdown 源码字节偏移 ↔ 纯文本 UTF-16 偏移双向映射**（兼容现有 `annotations.rs` 的锚点模型与过期批注磁盘复查）。
3. 设计 **`bounds_for_offset` 与 `reveal_range` 精确几何定位与滚动跳转**（支持 CodexHost 选区就地批注气泡锚定与点击右侧批注精确跳回正文）。

### 议题 3：`crates/app/src/composer/mod.rs` 多行内联灰字预测
请对比 `crates/app/src/composer/mod.rs` + `prediction.rs` 与 NSH 的原生 `Input` / `Editor` / `RichEditor` 能力：
- 给出在纯 Rust NSH 下实现多行内联灰字预测（光标后紧跟渲染、Tab 采纳、Esc 消除、方向键切换候选、IME 组合态严格抑制、采纳后一次 `Ctrl+Z` 撤销）的最佳实现方案；
- 若原生 Win32 `Input` 无法在多行文本中间像素级叠加 inline ghost span，明确拍板是采用 `nsh-base::Editor`/`RichEditor` 还是受控补丁/批准的精准替代方案（明确交互还原度与验收红线）。

### 议题 4：Linux GTK4 无 `backdropFilter` 时的局部毛玻璃方案
请核查 `nsh-upstream-ref/crates/nsh-platform-linux/src/`（`canvas.rs`、`shader.rs`、`window.rs`、`gpu_view.rs` 等）与 `crates/app/src/theme/mod.rs` 及 `third_party/gpui-pre/gpui-pre-wgpu` 的 Dual Kawase 实现：
- 评估在 NSH Linux GTK4 下通过 `Shader`/`ShaderEffect` 或 `nsh-platform-linux` 补丁实现 Dual Kawase 局部毛玻璃的可行性与成本；
- 给出最终拍板（补丁实现方案或批准的半透明材质替代方案，注明还原度与验收标准）。

### 议题 5：表格横滚、图片灯箱 `Shift+Wheel` 拦截、跨区拖拽与 Prompt Anchor Rail 动效
请核查 `crates/app/src/thread/table.rs`、`crates/app/src/thread/mod.rs`（灯箱）、`crates/app/src/thread/prompt_rail.rs`、`crates/app/src/composer/mod.rs`（`DraggedThreadRef`）与 NSH `ScrollView` / `drag.rs` / `input.rs` / `animation.rs`：
- 逐项确认 NSH 原生可 1:1 承接的能力 vs 需轻量补丁 vs 经你批准的替代方案。

### 议题 6：纯 Rust NSH 与 `workbench-core` 高频 60 tok/s 响应式桥接架构（面向工单 `205`）
- 基于 `nsh-core::reactive`（Signal/Memo/Effect）与 `workbench-core::command::CoreHandle`（`flume` 通道），设计不丢事件、零空闲重绘、支持 60 tok/s 流式输出、双窗口（主窗 + Settings 独立窗）共享状态的细粒度 Signal Store 架构与模块目录划分，确保 Stage 2 的 11 张并行工单文件零冲突。

## 输出要求
请直接输出结构化、可直接落盘为 `.workorders/200/DECISION-MEMO.md` 的完整技术定案文档（清晰给出每个议题的：**实证依据（文件名+行号/符号）→ 结论（1:1 原生 / 精准补丁 / 批准替代降级）→ 具体 API 与修改方案 → 验收标准**）。禁止泛泛而谈，一切必须有代码事实依据。
