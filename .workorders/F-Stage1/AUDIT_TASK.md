# Stage 1 完整里程碑终审任务书：`F-Stage1`（GPT 6.3 Astra Ultra）

- **审核模型（用户绝对红线）**：`codex / gpt-6.3-astra / ultra`
- **审核目标分支与精确 SHA**：`feat/nsh-migration` @ `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`
- **覆盖完整 Stage 1 里程碑（`201` + `202` + `203` + `204` + `205`）**：
  - `201`：受控 vendor `third_party/nsh/{nsh-base,nsh-platform-windows}` + `[patch."https://github.com/longbridge/nsh.git"]` + 纯 Rust 零 QuickJS/GPUI 启动壳 (`config.rs`, `runtime.rs`, `lib.rs`, `main.rs`)
  - `202`：`third_party/nsh/nsh-platform-windows` 精准补丁包（§1.1–§1.5：`insert_text` 原子撤销、无边框最大化双标题按钮、透明窗恢复闪烁、托盘菜单更新竞态/安全 owner 切换/原子条目更新/`tray_double_click`、CJK 弹窗淡出抖动；8/8 Win32 实测单测通过）
  - `203`：`third_party/nsh/nsh-base` `TextView` 精准补丁包（§2.1–§2.3 & §5.1：多色持久 `RangeHighlight`、双向 `SourceMap`、精确几何与 `reveal_precise`、表格横滚扩展点 `wrap_table_scroll`；273/273 `text_view` 单测通过）
  - `204`：Theme v7.2 令牌/15px 守护/45+ 字段 `UiPreferences` 持久化/Toast/FocusRing/Motion + 统一 `platform_open.rs` + 窗口壳/托盘/双窗协调器
  - `205`：60 tok/s 响应式桥接 (`bridge/**`)、细粒度 Signal Store (`store/**`)、双窗模型 v2 + 三栏光学骨架 (`shell/**`)、冻结跨域契约 (`contracts/**`) 与 11 个 Stage 2 零冲突功能插槽 (`features/**`)
- **前置 DeepSeek 单功能审查记录**：`R-201`、`R-202`、`R-203`（R2）、`R-204`、`R-205`（R3）均已通过（`approve_with_notes`，0 P0 / 0 P1）。
- **架构定案基准**：`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\200\DECISION-MEMO.md`

## 审查纪律
1. 你是**完整功能终审官（`F-Stage1`）**，仅做**只读端到端审计**，严禁修改任何代码、提交或运行 `cargo` 编译命令。
2. 请站在「**马上就要把 11 张 Stage 2 工单（`206`–`216`）分成 3 波高并发 `--worktree` 扇出，绝不能在并发中途返工推倒 Stage 1 父契约**」的架构视角，重点做以下 5 项完整里程碑核验：
   - **A. Stage 1 跨模块集成一致性（201+202+203+204+205 联合后是否真闭环）**：
     - 核查 `crates/app-nsh/src/main.rs` 是否已接通 `202` 提供的 Windows `AppOptions::tray_double_click`（以及与 `204`/`205` 的托盘泵/双窗恢复是否首尾咬合）；
     - 核查 `203` 的 `TextViewAnnotations` / `SourceMap` / `TableScrollHook` 是否已准备好被 `207` / `210` 直接使用，以及 `205` 的 `contracts/viewport.rs` (`TableViewportHook`) 与 `203` 的 `TableScrollContext` 类型/签名是否无缝衔接；
     - 核查 `crates/core`、`crates/cli`、`crates/relay`、`crates/app` 是否 0 侵入、0 破坏；`crates/app-nsh` 是否 0 GPUI / 0 QuickJS。
   - **B. Stage 2 11 单真·零冲突可开工评估（决定我们能否直接扇出 Wave 2A: `206`/`207`/`208`/`209`）**：
     - 逐一对照 `206`（sidebar）、`207`（transcript）、`208`（composer）、`209`（cards）、`210`（message_extras）、`211`（workspace）、`212`（auxiliary）、`213`（commands）、`214`（settings_shell）、`215`（settings_extra）、`216`（platform），核查 `contracts/{intent,ports,drag,viewport}.rs`、`store/**`、`shell/**`、`bridge/**` 是否存在**会导致 Stage 2 被迫回改父文件**的硬缺口！
     - 重点检查：
       - `206`/`207`/`208` 是否需要 `EventObserverRegistry` 观察流式事件，或仅用 `store::rows`/`DomainSignals` 即可；
       - `208` 的多行内联灰字预测 + `Input::insert_text`（`202`）是否能直接在 `features/composer/**` 落地；
       - `210` 的 `TextViewAnnotations` + `TableLightbox` + `ImageLightbox` + `PromptAnchorRail` 接入 `shell/overlays.rs` / `features/transcript/**` 的接口是否完整；
       - `214`/`215` 独立设置窗口的页面挂载、偏好读写与监控实时轮询门控是否完备。
   - **C. 95%–97% 视觉与交互还原度底座评估**：
     - 核查 `theme/**`、`window/**`、`shell/**`、`nsh-platform-windows`、`nsh-base` 的还原度基础是否扎实，是否有隐蔽的架构级降级或偏离 `200` 定案之处。
   - **D. 残余 P2 风险分诊（哪些必须现在修、哪些放心留到 216/217）**：
     - 重点复核 `R-202`、`R-203`、`R-204`、`R-205` 留下的 P2（如：`main.rs` Windows `tray_double_click: true`、退出 250ms 竞态、恢复期旧代命令未取消、裸键 `q/a/b` 消费、分隔条拖拽捕获、会话标签页持久化、`nsh-base` 独立 `Cargo.lock` 风险等），按 **80/20 法则** 明确区分：
       - **P0 / P1（必须修完再开 Wave 2A）**
       - **Stage 2 前可选 1 次集中微调（≤30 分钟高 ROI 收益，如要修请给出精准文件清单）**
       - **放心延后至 Stage 2 (`216`) 或 Stage 3 (`217`) 收口项**
   - **E. 明确的 Stage 2 放行裁决**。

## 必答输出格式
请将完整审核报告同时直接落盘至：
`C:\Users\cyt4b\Documents\WorkSpace\AAABiground\gpui-harness-workbench\.workorders\F-Stage1\AUDIT_REPORT.md`
（注意：只能写这一个 `.workorders/F-Stage1/AUDIT_REPORT.md` 报告文件，严禁修改任何源码/Cargo 文件），并在最终回复中给出：
1. **Verdict**：`go` / `go_with_prep_patch` / `block` 三选一
2. **Checked Commit SHA**：确认 `491ed1a5d9d7a8d57ed2c6410a588eb5ea6f1b1e`
3. **Must-Fix Before Wave 2A (P0/P1 or Prep Patch)**（如有，精确到文件、行号与修复方案）
4. **Stage-2 Wave 2A–2C Guidance**（给接下来 `206`–`216` 执行者的最关键接口与避坑提示）
5. **Deferred to 216 / 217**（明确延后清单）
