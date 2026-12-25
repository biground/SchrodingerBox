# Workorder System Config (`gpui-harness-workbench` / NSH Full Migration)

- **Project**: `gpui-harness-workbench` / SchrodingerBox (`SB`) — 非 Unity 工程，允许使用 `--worktree` 隔离并发
- **Host CLI**: `$env:SB_CLI_PATH`（统一使用 `delegate start` / `thread read` / `thread send` / `thread status` / `thread watch` / `thread cancel`，严禁打印任何 `SB_SESSION_TOKEN` / `WORKBENCH_SESSION_TOKEN`）
- **Supervisor (`S`)**: `thr-1a2a8ed212e-1091`（`agy / gemini-4-neon / xhigh`，主监督，零直改业务源码，唯一写者维护 `.workorders/`）
- **Permission Mode**: 已实证当前主监督进程以 `--dangerously-skip-permissions` 运行，且核心 `crates/core` 具备子代理权限继承（WO-026）
- **Integration Branch (NSH Migration)**: `feat/nsh-migration`（从 `main` @ `45f594a` 切出；既有 GPUI 工单 `001`~`149` 与 `main` 分支完全保留不受影响）
- **Ticket Namespace (NSH Migration)**: `200` 系列（`200` 为架构/疑难特性决策基线，`201`+ 为施工与补丁工单，不与既有 `001`~`149` 冲突）

## Model Routing (User Explicit Mandate — 最高优先级，严禁擅自更改或降档)

- **Supervisor (`S`)**: `--harness agy --model gemini-4-neon --thinking xhigh`
- **Builder (`standard` / `heavy` / bugfix)**: `--harness agy --model gemini-4-neon --thinking high`
- **Single-Feature Reviewer (`R-*`)**:
  - Primary: `--harness pi --model magpie/group/deepseek-flash --thinking high`
  - Fallback (ONLY when DeepSeek/Pi unavailable): `--harness agy --model gemini-4-hydrogen --thinking xhigh`
- **GPT Seat (绝对红线 — 全流程唯一允许的 GPT 模型与档位)**:
  - `--harness codex --model gpt-6.3-astra --thinking ultra`
  - 用途 1：**完整功能审核 (`F-*`)** — 每完成一个完整功能点后必须由其端到端核验功能完整性、95%–97% 还原度、边界体验与回归风险
  - 用途 2：**疑难 GPUI 特性替代/降级强制前置讨论** — 任何难以 1:1 实现的 GPUI 特性严禁主监督或执行者自行降级，必须先派讨论会话与 GPT 6.3 Astra Ultra 产出明确落盘方案后，再交 Neon high 执行

## Cargo Build & CPU Protection Rule (Hard Gate)

- **严禁施工/审查子代理自行并发运行 `cargo build` / `cargo check` / `cargo test`**，防止多路并发 Rust 编译打满 CPU/内存导致系统卡死。
- 所有施工子代理在独立 worktree 内完成编辑与 `git commit` 后直接回报，由主监督 `S` **统一串行**设置 `$env:CARGO_BUILD_JOBS = "2"` 执行 `cargo check` / `cargo test` 并将编译测试结果回传。

## Dual-Review, Merge & Acceptance Gates

1. **第一层审核（单功能点代码审查 `R-*`）**：每单完成后必须派 DeepSeek（故障回退 Hydrogen Xhigh）对准确 `HEAD SHA` 输出三级机读裁决（`REVIEW <单号> <SHA> approve|approve_with_notes|request_changes`）。
2. **第二层审核（完整功能点审核 `F-*`）**：每完成一个完整功能点（或阶段大模块闭环）必须额外派 GPT 6.3 Astra Ultra 进行完整功能与还原度审核。
3. **防漏合与人工唯一结单**：合入 `feat/nsh-migration` 后必须核验提交祖先链与单测通过；AI 预验通过一律只进 `human_check`（🙋 待验收），仅人工结构化确认后方可进入 `done`。
