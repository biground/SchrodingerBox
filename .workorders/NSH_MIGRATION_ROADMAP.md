# SchrodingerBox (`gpui-harness-workbench`) → Native Shell (`longbridge/nsh`) 全量迁移路线图与功能矩阵

- **目标还原度**：95%–97% 上限（通过精准 `nsh-base` / `nsh-platform-windows` / 跨平台补丁冲刺上限）
- **集成分支**：`feat/nsh-migration`（基线 `main` @ `45f594a`）
- **NSH 上游基线**：`https://github.com/longbridge/nsh.git` v0.11.0 @ `ab16019f626539bd27e533b70adfb9a36e132335`（Rust edition 2024，纯 Rust 模式 `default-features = false`，零 QuickJS 开销）
- **复用边界**：`crates/core`（~18.5 万行）、`crates/cli`、`crates/relay`、`mobile/peer-client` 零 GPUI 依赖，直接复用。
- **迁移策略**：先以 `crates/app-nsh`（二进制 `sb-nsh`）并行构建完整 NSH UI，保留 `crates/app` 作为同仓 1:1 对照基线；完成全量功能与双审闭环后，在收官单 `218` 切换主二进制 `sb` 并清退 GPUI 与 `third_party/gpui-pre`。

---

## 一、`crates/app` 全量功能面盘点（50 个源文件，141,956 LOC）

| 域 | 文件数 | 总行数 | 源文件清单 | 对应迁移工单 |
|---|---:|---:|---|---|
| **启动与生命周期** | 1 | 1,593 | `main.rs` | `201` (启动壳/CLI/DB/CoreRuntime) + `204` (双窗/托盘接线) + `217` (自动化压测) |
| **主题与动效** | 2 | 5,819 | `theme/mod.rs` (5,210), `theme/motion.rs` (609) | `204` |
| **窗口与系统托盘** | 2 | 1,781 | `window/mod.rs` (953), `window/tray.rs` (828) | `202` (Windows 补丁) + `204` |
| **主布局与核心桥接** | 14 | 39,918 | `layout/mod.rs` (4,035), `view.rs` (4,622), `events.rs` (2,541), `navigation.rs` (3,989), `session_tabs.rs` (2,712), `compose.rs` (5,641), `transcript.rs` (3,209), `palette.rs` (1,234), `files.rs` (725), `peers.rs` (744), `import_sessions.rs` (1,577), `scratchpad.rs` (603), `automation.rs` (501), `tests.rs` (7,785) | `205` (骨架/桥接) + `206`~`213` (域迁入) + `217` (全量测试) |
| **左侧栏与远端对等面板** | 2 | 16,713 | `sidebar/mod.rs` (15,226), `sidebar/peer_panel.rs` (1,487) | `206` |
| **主对话流与高级交互** | 6 | 19,735 | `thread/mod.rs` (10,511), `annotations.rs` (3,210), `watch_notice.rs` (1,979), `table.rs` (1,451), `watchdog.rs` (1,424), `prompt_rail.rs` (1,160) | `203` (`TextView` 补丁) + `207` (对话流/Watch/Watchdog) + `210` (表格/灯箱/批注/标尺) |
| **悬浮输入坞与上下文栏** | 5 | 14,052 | `composer/mod.rs` (6,844), `usage_bar.rs` (4,260), `slash.rs` (1,671), `prediction.rs` (671), `mention.rs` (606) | `202` (`Input::insert_text` 补丁) + `208` |
| **交互式卡片** | 1 | 5,096 | `cards/mod.rs` (5,096) | `209` |
| **右侧 440 DIP 工作区** | 4 | 15,392 | `right_panel/mod.rs` (4,312), `files.rs` (7,955), `btw.rs` (1,625), `scratchpad.rs` (1,500) | `211` (Approvals/Compare/Diff/Library/Context) + `212` (BTW/Scratchpad) |
| **独立设置窗口** | 13 | 21,857 | `settings/mod.rs` (4,791), `state.rs` (2,392), `qr.rs` (625), `updater.rs` (289), `pages/{mod,appearance,archived,background,engines,monitor,peers,usage,workspaces}.rs` | `214` (设置主壳/外观/引擎/工作区/归档/后台/更新) + `215` (Peers 7.3k/QR/Usage/Monitor) |

---

## 二、NSH 框架受控补丁清单（`third_party/nsh/`）

参照 `third_party/gpui-pre` 的 `[patch.*]` 模式管理，最小侵入、全覆盖单测：

1. **`third_party/nsh/nsh-platform-windows`（工单 `202`）**：
   - `Input::insert_text`（Win32 RichEdit/Edit 原子插入并合并撤销栈，实现采纳内联预测后一次 `Ctrl+Z` 原子撤销）；
   - Windows 无边框 + 透明背景最大化双标题栏按钮修复；
   - 透明窗最小化/还原闪烁修复；
   - 系统托盘菜单动态更新竞态修复（`tray.rs` / `chrome.rs`）；
   - 多行中文弹窗/输入法浮层淡出抖动修复（`popup.rs` / `text_input.rs`）。
2. **`third_party/nsh/nsh-base`（工单 `203`）**：
   - `TextView` 多色持久化 `RangeHighlight`（支持自定义颜色、高亮 ID、悬停/点击回调，复用 `search.rs` 零重排块切分架构）；
   - Markdown 源码字节偏移 ↔ 纯文本 UTF-16 偏移双向映射表；
   - `bounds_for_offset` / `reveal_range` 精确几何定位与滚动跳转（服务 CodexHost 选区就地批注气泡与批注跳转）。
3. **`third_party/nsh/nsh-platform-linux` / `nsh-core`（按 `200` 讨论落盘，工单 `216` 落地）**：
   - Linux GTK4 无原生 `backdropFilter` 时的局部毛玻璃方案（Dual Kawase WGSL / NSH `Shader` 或经 GPT 6.3 Astra Ultra 批准的替代方案）；
   - 若需事件底层支持：表格横向滚轮与图片灯箱 `Shift+Wheel` 拦截钩子。

---

## 三、需前置拉 GPT 6.3 Astra Ultra 讨论的疑难 GPUI 特性清单（工单 `200`）

1. **多行内联灰字预测 (`composer/mod.rs`) + `Input::insert_text` 原子撤销**
2. **`TextView` 持久化多色批注高亮 + 偏移双向映射 + `bounds_for_offset`/`reveal_range`**
3. **Linux GTK4 无 `backdropFilter` 的 Dual Kawase 局部毛玻璃 + Windows 透明/无边框/托盘/CJK 弹窗 4 项边缘缺陷**
4. **Markdown 表格横向滚轮 & 图片灯箱 `Shift+Wheel` 拦截**
5. **跨区域拖拽会话引用 (`DraggedThreadRef`) 与右侧 Prompt Anchor Rail Dock 波浪悬停动效（零空闲重绘）**
6. **纯 Rust NSH 与 `workbench-core` 高频 60 tok/s 流式事件信号桥接架构**

---

## 四、分阶段执行路线图

### Phase 0 — 架构定案与全量盘点审计（立即启动）
- **`200` [GPT 6.3 Astra Ultra]**：上述 6 项疑难 GPUI 特性 + `nsh-base`/`nsh-platform-windows` 精确补丁架构方案定案（产出 `.workorders/200/DECISION-MEMO.md`）
- **`200-audit` [DeepSeek Pi]**：连通性验证 + 对 `crates/app` 全 50 文件做盲区复核，补充任何遗漏的功能点/快捷键/状态细节

### Stage 1 — 大模块集中开发（主干打通，可编译可运行）
- **`201` [Neon high]**：`third_party/nsh` 受控 vendor 脚手架 + `[patch."https://github.com/longbridge/nsh.git"]` + `crates/app-nsh` 纯 Rust 启动壳（CLI `AutomationConfig`、SQLite DB、CoreRuntime、父进程看门狗、主窗入口）
- **`202` [Neon high]**：`nsh-platform-windows` 5 项精准补丁与单测（依赖 `200` + `201`）
- **`203` [Neon high]**：`nsh-base` `TextView` 批注高亮/偏移映射/定位跳转补丁与单测（依赖 `200` + `201`）
- **`204` [Neon high]**：Theme v7.2 令牌/字号 15px 守护/Motion + 窗口壳/托盘/双窗生命周期（依赖 `201` + `202`）
- **`205` [Neon high]**：`CoreHandle` ↔ NSH Signals 响应式状态桥 + 44px 顶栏/内存监控/会话标签 + 三栏主布局与外移防误触拖拽线（依赖 `204`）
- **Stage 1 里程碑双审**：每单过 DeepSeek `R-*`，主干闭环后过 GPT 6.3 Astra Ultra `F-*`

### Stage 2 — 小模块高并发开发（`--worktree` 零文件冲突扇出）
- **Wave 2A（4 路并发）**：
  - `206` 左侧栏 AC-1 四级委派树 / 进行中多活 / B4 运行指示器 / Peer 面板
  - `207` 主对话流 / 过程折叠 / 工具合并卡 / Watch 协作脉络卡 / 编辑回退重跑 / `thread://` 跳转
  - `208` 底部悬浮输入坞 / 多行灰字预测 / `/` 斜杠 / `@` 提及 / 排队模式 / 执行计划 / 用量上下文栏
  - `209` 交互式卡片（审批 / 问答 / Myers Diff / 计划 / 告警去重 Toast）
- **Wave 2B（4 路并发）**：
  - `210` 流式 Markdown 表格横滚 / 图片灯箱 `Shift+Wheel` / CodexHost 就地批注 / Prompt Anchor Rail Dock 动效
  - `211` 右侧 440 DIP 工作区（跨会话审批 / 只读对照互换 / Worktree Diff 行批注 / Library 双列缩略图与 HTML 快照 / Context）
  - `212` 右侧 BTW 副通道与 Scratchpad 草稿本
  - `213` `Ctrl+K` 五域命令面板与本地会话导入弹窗
- **Wave 2C（3 路并发）**：
  - `214` 独立设置窗口（主壳 / 外观 / 引擎默认模型与档位 / 工作区 / 已归档 / 后台 / 自动更新）
  - `215` 设置 Peers（mTLS / QR 配对 / 授权粒度）/ Usage 统计图表 / Monitor 系统监控
  - `216` 跨平台适配（Linux GTK4 局部毛玻璃 / macOS 快捷键与目录 / CI 打包脚本预适配）
- **双审机制**：每个小单完成即派 DeepSeek `R-*` 审查；每个完整功能模块闭环额外派 GPT 6.3 Astra Ultra `F-*` 做完整性与 95%–97% 还原度审核。

### Stage 3 — 全量联调、回归验证与切换收官
- **`217` [Neon high]**：全量行为测试套件迁移（覆盖 `layout/tests.rs` 关键契约 + M0 回放 / M1 内存 / 60 tok/s 性能基准 + 15px 静态守护）与端到端冒烟
- **`218` [Neon high]**：正式切换 `sb` 主二进制至 NSH、清退 GPUI 与 `third_party/gpui-pre`、同步多平台打包与发布检查（双审 + GPT 6.3 Astra Ultra 终验后进入 `human_check`）
